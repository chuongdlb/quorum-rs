//! Port of `core/rawdb/chain_iterator.go`: rebuilding the hash-to-number index from the
//! freezer and (un)indexing transaction lookups over block ranges, using one sequential
//! database reader and a pool of decoding workers exactly like the Go goroutines.

use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use quorum_common::Hash;
use quorum_rlp as rlp;
use quorum_types::Body;

use super::accessors_chain::{bytes_to_hash, write_head_fast_block_hash, write_head_header_hash, write_header_number, write_tx_index_tail};
use super::accessors_chain_blocks::read_canonical_body_rlp;
use super::accessors_indexes::{delete_tx_lookup_entries, write_tx_lookup_entries};
use super::crit;
use super::schema::FREEZER_HASH_TABLE;
use crate::{Database, IDEAL_BATCH_SIZE};

/// The Go `interrupt chan struct{}`: closing it aborts a running (un)indexing. Clones share
/// the same signal; "no interrupt" (a nil channel) is `None` where an `Option` is taken.
#[derive(Clone, Debug, Default)]
pub struct Interrupt(Arc<AtomicBool>);

impl Interrupt {
    pub fn new() -> Interrupt {
        Interrupt::default()
    }

    /// Go `close(interrupt)`; closing twice is harmless here.
    pub fn close(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_closed(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

fn closed(i: &Option<Interrupt>) -> bool {
    i.as_ref().map_or(false, |i| i.is_closed())
}

/// Go `InitDatabaseFromFreezer`: reinitializes an empty database from a previous batch of
/// frozen ancient blocks. The method iterates over all the frozen blocks and injects into
/// the database the block hash->number mappings.
pub fn init_database_from_freezer(db: &dyn Database) {
    // If we can't access the freezer or it's empty, abort
    let frozen = match db.ancients() {
        Ok(n) if n != 0 => n,
        _ => return,
    };
    let batch = db.new_batch();
    let start = Instant::now();
    let mut logged = start.checked_sub(Duration::from_secs(7)).unwrap_or(start); // Unindex during import is fast, don't double log
    let mut hash = Hash::default();
    for i in 0..frozen {
        // Since the freezer has all data in sequential order on a file, it would be 'neat'
        // to read more data in one go (as Go notes, that needs an API change).
        match db.ancient(FREEZER_HASH_TABLE, i) {
            Ok(h) => hash = bytes_to_hash(&h),
            Err(e) => crit("Failed to init database from freezer", &e),
        }
        write_header_number(&*batch, &hash, i);
        // If enough data was accumulated in memory or we're at the last block, dump to disk
        if batch.value_size() > IDEAL_BATCH_SIZE {
            if let Err(e) = batch.write() {
                crit("Failed to write data to db", &e);
            }
            batch.reset();
        }
        // If we've spent too much time already, notify the user of what we're doing
        if logged.elapsed() > Duration::from_secs(8) {
            eprintln!("INFO  Initializing database from freezer total={frozen} number={i} hash={hash} elapsed={:?}", start.elapsed());
            logged = Instant::now();
        }
    }
    if let Err(e) = batch.write() {
        crit("Failed to write data to db", &e);
    }
    batch.reset();

    write_head_header_hash(db, &hash);
    write_head_fast_block_hash(db, &hash);
    eprintln!("INFO  Initialized database from freezer blocks={frozen} elapsed={:?}", start.elapsed());
}

/// Go `blockTxHashes`: the transaction hashes of one block.
#[derive(Debug)]
pub struct BlockTxHashes {
    pub number: u64,
    pub hashes: Vec<Hash>,
}

struct NumberRlp {
    number: u64,
    rlp: Vec<u8>,
}

/// Sends on a bounded channel, giving up once the interrupt is closed (Go `select` on the
/// send and `<-interrupt`) or the receiving side is gone.
fn send_or_interrupt<T>(tx: &SyncSender<T>, mut v: T, interrupt: &Option<Interrupt>) -> bool {
    loop {
        if closed(interrupt) {
            return false;
        }
        match tx.try_send(v) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(x)) => {
                v = x;
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

/// Go `iterateTransactions`: iterates over all transactions in the (canonical) block
/// number(s) given, and yields the hashes on a channel. If the interrupt is closed, the
/// iteration is aborted and the result channel is closed. Returns `None` (Go `nil`) for an
/// empty range.
pub fn iterate_transactions(
    db: &Arc<dyn Database>,
    from: u64,
    to: u64,
    reverse: bool,
    interrupt: Option<Interrupt>,
) -> Option<Receiver<BlockTxHashes>> {
    // One thread sequentially reads data from db
    if to == from {
        return None;
    }
    let mut threads = to.wrapping_sub(from);
    let cpus = thread::available_parallelism().map(|n| n.get() as u64).unwrap_or(1);
    if threads > cpus {
        threads = cpus;
    }
    let (rlp_tx, rlp_rx) = sync_channel::<NumberRlp>((threads * 2) as usize); // raw rlp is sent over this channel
    let (hashes_tx, hashes_rx) = sync_channel::<BlockTxHashes>((threads * 2) as usize); // hashes are sent over this one

    // lookup runs in one instance
    {
        let (db, interrupt) = (db.clone(), interrupt.clone());
        thread::spawn(move || {
            let (mut n, end) = if reverse { (to - 1, from.wrapping_sub(1)) } else { (from, to) };
            while n != end {
                let data = read_canonical_body_rlp(&*db, n);
                // Feed the block to the aggregator, or abort on interrupt
                if !send_or_interrupt(&rlp_tx, NumberRlp { number: n, rlp: data }, &interrupt) {
                    return;
                }
                n = if reverse { n.wrapping_sub(1) } else { n + 1 };
            }
            // dropping rlp_tx closes the channel (Go `defer close(rlpCh)`)
        });
    }
    // process runs in parallel; the last worker to exit closes the result channel because
    // every worker owns a clone of the sender.
    let rlp_rx = Arc::new(Mutex::new(rlp_rx));
    for _ in 0..threads {
        let (rx, tx, interrupt) = (rlp_rx.clone(), hashes_tx.clone(), interrupt.clone());
        thread::spawn(move || loop {
            let data = match rx.lock().unwrap().recv() {
                Ok(d) => d,
                Err(_) => return,
            };
            let body: Body = match rlp::decode(&data.rlp) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("WARN  Failed to decode block body block={} error={e}", data.number);
                    return;
                }
            };
            let hashes: Vec<Hash> = body.transactions.iter().map(|tx| tx.hash()).collect();
            // Feed the block to the aggregator, or abort on interrupt
            if !send_or_interrupt(&tx, BlockTxHashes { number: data.number, hashes }, &interrupt) {
                return;
            }
        });
    }
    drop(hashes_tx);
    Some(hashes_rx)
}

/// A max-priority queue entry (Go `prque`; ties are broken arbitrarily there as well).
struct Entry {
    prio: i64,
    item: BlockTxHashes,
}

impl PartialEq for Entry {
    fn eq(&self, o: &Self) -> bool {
        self.prio == o.prio
    }
}
impl Eq for Entry {}
impl PartialOrd for Entry {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Entry {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.prio.cmp(&o.prio)
    }
}

/// Go `indexTransactions`: creates txlookup indices of the specified block range.
///
/// This function iterates the canonical chain in reverse order, which has one main
/// advantage: the tx index tail flag can be written periodically even before the whole
/// indexing procedure is finished, so that the procedure can be resumed quickly next time.
///
/// The whole procedure is interrupted if the interrupt is closed. `hook` is the testing
/// hook of `indexTransactionsForTesting`.
fn index_transactions_inner(
    db: &Arc<dyn Database>,
    from: u64,
    to: u64,
    interrupt: Option<Interrupt>,
    hook: Option<&dyn Fn(u64) -> bool>,
) {
    // short circuit for invalid range
    if from >= to {
        return;
    }
    let hashes_ch = iterate_transactions(db, from, to, true, interrupt.clone()).expect("non-empty range");
    let batch = db.new_batch();
    let start = Instant::now();
    let mut logged = start.checked_sub(Duration::from_secs(7)).unwrap_or(start);
    // Since we iterate in reverse, we expect the first number to come in to be [to-1].
    // Therefore, setting last_num to `to` means that the queue gap-evaluation will work.
    let mut last_num = to;
    let mut queue: BinaryHeap<Entry> = BinaryHeap::new();
    // for stats reporting
    let (mut blocks, mut txs) = (0usize, 0usize);

    for delivery in hashes_ch {
        // Push the delivery into the queue and process contiguous ranges. Since we iterate
        // in reverse, lower numbers have lower prio, and we can use the number directly as
        // the prio marker.
        queue.push(Entry { prio: delivery.number as i64, item: delivery });
        while let Some(top) = queue.peek() {
            // If the next available item is gapped, return
            if top.prio != last_num.wrapping_sub(1) as i64 {
                break;
            }
            // For testing
            if let Some(h) = hook {
                if !h(last_num.wrapping_sub(1)) {
                    break;
                }
            }
            // Next block available, pop it off and index it
            let delivery = queue.pop().unwrap().item;
            last_num = delivery.number;
            write_tx_lookup_entries(&*batch, delivery.number, &delivery.hashes);
            blocks += 1;
            txs += delivery.hashes.len();
            // If enough data was accumulated in memory or we're at the last block, dump to disk
            if batch.value_size() > IDEAL_BATCH_SIZE {
                write_tx_index_tail(&*batch, last_num); // Also write the tail here
                if let Err(e) = batch.write() {
                    crit("Failed writing batch to db", &e);
                }
                batch.reset();
            }
            // If we've spent too much time already, notify the user of what we're doing
            if logged.elapsed() > Duration::from_secs(8) {
                eprintln!(
                    "INFO  Indexing transactions blocks={blocks} txs={txs} tail={last_num} total={} elapsed={:?}",
                    to - from,
                    start.elapsed()
                );
                logged = Instant::now();
            }
        }
    }
    // Flush the new indexing tail and the last committed data. It can also happen that the
    // last batch is empty because nothing to index, but the tail has to be flushed anyway.
    write_tx_index_tail(&*batch, last_num);
    if let Err(e) = batch.write() {
        crit("Failed writing batch to db", &e);
    }
    if !closed(&interrupt) {
        eprintln!("INFO  Indexed transactions blocks={blocks} txs={txs} tail={last_num} elapsed={:?}", start.elapsed());
    }
}

/// Go `IndexTransactions`: creates txlookup indices of the specified block range `[from, to)`.
pub fn index_transactions(db: &Arc<dyn Database>, from: u64, to: u64, interrupt: Option<Interrupt>) {
    index_transactions_inner(db, from, to, interrupt, None);
}

/// Go `indexTransactionsForTesting`: the debug version with an additional hook.
pub fn index_transactions_for_testing(
    db: &Arc<dyn Database>,
    from: u64,
    to: u64,
    interrupt: Option<Interrupt>,
    hook: &dyn Fn(u64) -> bool,
) {
    index_transactions_inner(db, from, to, interrupt, Some(hook));
}

/// Go `unindexTransactions`: removes txlookup indices of the specified block range.
fn unindex_transactions_inner(
    db: &Arc<dyn Database>,
    from: u64,
    to: u64,
    interrupt: Option<Interrupt>,
    hook: Option<&dyn Fn(u64) -> bool>,
) {
    // short circuit for invalid range
    if from >= to {
        return;
    }
    let hashes_ch = iterate_transactions(db, from, to, false, interrupt.clone()).expect("non-empty range");
    let batch = db.new_batch();
    let start = Instant::now();
    let mut logged = start.checked_sub(Duration::from_secs(7)).unwrap_or(start);
    // we expect the first number to come in to be [from]. Therefore, setting next_num to
    // `from` means that the queue gap-evaluation will work correctly
    let mut next_num = from;
    let mut queue: BinaryHeap<Entry> = BinaryHeap::new();
    // for stats reporting
    let (mut blocks, mut txs) = (0usize, 0usize);

    // Otherwise spin up the concurrent iterator and unindexer
    for delivery in hashes_ch {
        // Push the delivery into the queue and process contiguous ranges.
        queue.push(Entry { prio: -(delivery.number as i64), item: delivery });
        while let Some(top) = queue.peek() {
            // If the next available item is gapped, return
            if -top.prio != next_num as i64 {
                break;
            }
            // For testing
            if let Some(h) = hook {
                if !h(next_num) {
                    break;
                }
            }
            let delivery = queue.pop().unwrap().item;
            next_num = delivery.number + 1;
            delete_tx_lookup_entries(&*batch, &delivery.hashes);
            txs += delivery.hashes.len();
            blocks += 1;

            // If enough data was accumulated in memory or we're at the last block, dump to
            // disk. A batch counts the size of deletion as '1', so we need to flush more
            // often than that.
            if blocks % 1000 == 0 {
                write_tx_index_tail(&*batch, next_num);
                if let Err(e) = batch.write() {
                    crit("Failed writing batch to db", &e);
                }
                batch.reset();
            }
            // If we've spent too much time already, notify the user of what we're doing
            if logged.elapsed() > Duration::from_secs(8) {
                eprintln!("INFO  Unindexing transactions blocks={blocks} txs={txs} total={} elapsed={:?}", to - from, start.elapsed());
                logged = Instant::now();
            }
        }
    }
    // Flush the new indexing tail and the last committed data. It can also happen that the
    // last batch is empty because nothing to unindex, but the tail has to be flushed anyway.
    write_tx_index_tail(&*batch, next_num);
    if let Err(e) = batch.write() {
        crit("Failed writing batch to db", &e);
    }
    if !closed(&interrupt) {
        eprintln!("INFO  Unindexed transactions blocks={blocks} txs={txs} tail={to} elapsed={:?}", start.elapsed());
    }
}

/// Go `UnindexTransactions`: removes txlookup indices of the specified block range
/// `[from, to)`.
pub fn unindex_transactions(db: &Arc<dyn Database>, from: u64, to: u64, interrupt: Option<Interrupt>) {
    unindex_transactions_inner(db, from, to, interrupt, None);
}

/// Go `unindexTransactionsForTesting`: the debug version with an additional hook.
pub fn unindex_transactions_for_testing(
    db: &Arc<dyn Database>,
    from: u64,
    to: u64,
    interrupt: Option<Interrupt>,
    hook: &dyn Fn(u64) -> bool,
) {
    unindex_transactions_inner(db, from, to, interrupt, Some(hook));
}
