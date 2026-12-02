//! Port of `core/tx_list.go`.

use crate::tx_pool::{num_slots, TxLookup};
use quorum_common::heap::{self, Interface};
use quorum_common::{Hash, U256};
use quorum_types::Transaction;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) type Tx = Arc<Transaction>;

/// nonceHeap is a heap.Interface implementation over 64bit unsigned integers for retrieving
/// sorted transactions from the possibly gapped future queue.
#[derive(Default)]
pub(crate) struct NonceHeap(pub(crate) Vec<u64>);

impl Interface for NonceHeap {
    type Item = u64;
    fn len(&self) -> usize {
        self.0.len()
    }
    fn less(&self, i: usize, j: usize) -> bool {
        self.0[i] < self.0[j]
    }
    fn swap(&mut self, i: usize, j: usize) {
        self.0.swap(i, j)
    }
    fn push(&mut self, x: u64) {
        self.0.push(x)
    }
    fn pop(&mut self) -> u64 {
        self.0.pop().expect("pop of empty nonce heap")
    }
}

/// txSortedMap is a nonce->transaction hash map with a heap based index to allow iterating over
/// the contents in a nonce-incrementing way.
#[derive(Default)]
pub(crate) struct TxSortedMap {
    /// Hash map storing the transaction data
    pub(crate) items: HashMap<u64, Tx>,
    /// Heap of nonces of all the stored transactions (non-strict mode)
    index: NonceHeap,
    /// Cache of the transactions already sorted
    cache: Option<Vec<Tx>>,
}

impl TxSortedMap {
    /// newTxSortedMap creates a new nonce-sorted transaction map.
    pub(crate) fn new() -> TxSortedMap {
        TxSortedMap::default()
    }

    /// Get retrieves the current transactions associated with the given nonce.
    pub(crate) fn get(&self, nonce: u64) -> Option<&Tx> {
        self.items.get(&nonce)
    }

    /// Put inserts a new transaction into the map, also updating the map's nonce index. If a
    /// transaction already exists with the same nonce, it's overwritten.
    pub(crate) fn put(&mut self, tx: Tx) {
        let nonce = tx.nonce();
        if !self.items.contains_key(&nonce) {
            heap::push(&mut self.index, nonce);
        }
        self.items.insert(nonce, tx);
        self.cache = None;
    }

    /// Forward removes all transactions from the map with a nonce lower than the provided
    /// threshold. Every removed transaction is returned for any post-removal maintenance.
    pub(crate) fn forward(&mut self, threshold: u64) -> Vec<Tx> {
        let mut removed = Vec::new();

        // Pop off heap items until the threshold is reached
        while !self.index.0.is_empty() && self.index.0[0] < threshold {
            let nonce = heap::pop(&mut self.index);
            removed.push(self.items.remove(&nonce).expect("indexed nonce missing"));
        }
        // If we had a cached order, shift the front
        if let Some(c) = &mut self.cache {
            c.drain(..removed.len());
        }
        removed
    }

    /// Filter iterates over the list of transactions and removes all of them for which the
    /// specified function evaluates to true. Filter, as opposed to 'filter', re-initialises the
    /// heap after the operation is done. If you want to do several consecutive filterings, it's
    /// therefore better to first do a .filter(func1) followed by .Filter(func2) or reheap()
    pub(crate) fn filter_reheap(&mut self, f: impl FnMut(&Tx) -> bool) -> Vec<Tx> {
        let removed = self.filter(f);
        // If transactions were removed, the heap and cache are ruined
        if !removed.is_empty() {
            self.reheap();
        }
        removed
    }

    pub(crate) fn reheap(&mut self) {
        self.index.0 = self.items.keys().copied().collect();
        heap::init(&mut self.index);
        self.cache = None;
    }

    /// filter is identical to Filter, but **does not** regenerate the heap. This method should
    /// only be used if followed immediately by a call to Filter or reheap()
    pub(crate) fn filter(&mut self, mut f: impl FnMut(&Tx) -> bool) -> Vec<Tx> {
        let mut removed = Vec::new();

        // Collect all the transactions to filter out
        let nonces: Vec<u64> = self.items.iter().filter(|(_, tx)| f(tx)).map(|(n, _)| *n).collect();
        for nonce in nonces {
            removed.push(self.items.remove(&nonce).unwrap());
        }
        if !removed.is_empty() {
            self.cache = None;
        }
        removed
    }

    /// Cap places a hard limit on the number of items, returning all transactions exceeding
    /// that limit.
    pub(crate) fn cap(&mut self, threshold: usize) -> Vec<Tx> {
        // Short circuit if the number of items is under the limit
        if self.items.len() <= threshold {
            return Vec::new();
        }
        // Otherwise gather and drop the highest nonce'd transactions
        let mut drops = Vec::new();

        self.index.0.sort_unstable();
        let mut size = self.items.len();
        while size > threshold {
            let nonce = self.index.0[size - 1];
            drops.push(self.items.remove(&nonce).unwrap());
            size -= 1;
        }
        self.index.0.truncate(threshold);
        heap::init(&mut self.index);

        // If we had a cache, shift the back
        if let Some(c) = &mut self.cache {
            let n = c.len() - drops.len();
            c.truncate(n);
        }
        drops
    }

    /// Remove deletes a transaction from the maintained map, returning whether the transaction
    /// was found.
    pub(crate) fn remove(&mut self, nonce: u64) -> bool {
        // Short circuit if no transaction is present
        if !self.items.contains_key(&nonce) {
            return false;
        }
        // Otherwise delete the transaction and fix the heap index
        for i in 0..self.index.0.len() {
            if self.index.0[i] == nonce {
                heap::remove(&mut self.index, i);
                break;
            }
        }
        self.items.remove(&nonce);
        self.cache = None;

        true
    }

    /// Ready retrieves a sequentially increasing list of transactions starting at the provided
    /// nonce that is ready for processing. The returned transactions will be removed from the
    /// list.
    ///
    /// Note, all transactions with nonces lower than start will also be returned to prevent
    /// getting into and invalid state. This is not something that should ever happen but better
    /// to be self correcting than failing!
    pub(crate) fn ready(&mut self, start: u64) -> Vec<Tx> {
        // Short circuit if no transactions are available
        if self.index.0.is_empty() || self.index.0[0] > start {
            return Vec::new();
        }
        // Otherwise start accumulating incremental transactions
        let mut ready = Vec::new();
        let mut next = self.index.0[0];
        while !self.index.0.is_empty() && self.index.0[0] == next {
            ready.push(self.items.remove(&next).unwrap());
            heap::pop(&mut self.index);
            next = next.wrapping_add(1);
        }
        self.cache = None;

        ready
    }

    /// Len returns the length of the transaction map.
    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    fn flatten_cached(&mut self) -> &Vec<Tx> {
        // If the sorting was not cached yet, create and cache it
        if self.cache.is_none() {
            let mut c: Vec<Tx> = self.items.values().cloned().collect();
            c.sort_by_key(|t| t.nonce());
            self.cache = Some(c);
        }
        self.cache.as_ref().unwrap()
    }

    /// Flatten creates a nonce-sorted slice of transactions based on the loosely sorted
    /// internal representation. The result of the sorting is cached in case it's requested
    /// again before any modifications are made to the contents.
    pub(crate) fn flatten(&mut self) -> Vec<Tx> {
        // Copy the cache to prevent accidental modifications
        self.flatten_cached().clone()
    }

    /// LastElement returns the last element of a flattened list, thus, the transaction with the
    /// highest nonce
    pub(crate) fn last_element(&mut self) -> Tx {
        self.flatten_cached().last().expect("last element of empty list").clone()
    }
}

/// txList is a "list" of transactions belonging to an account, sorted by account nonce. The
/// same type can be used both for storing contiguous transactions for the executable/pending
/// queue; and for storing gapped transactions for the non-executable/future queue, with minor
/// behavioral changes.
pub(crate) struct TxList {
    /// Whether nonces are strictly continuous or not
    strict: bool,
    /// Heap indexed sorted hash map of the transactions
    pub(crate) txs: TxSortedMap,

    /// Price of the highest costing transaction (reset only if exceeds balance)
    costcap: U256,
    /// Gas limit of the highest spending transaction (reset only if exceeds block limit)
    gascap: u64,
}

impl TxList {
    /// newTxList create a new transaction list for maintaining nonce-indexable fast, gapped,
    /// sortable transaction lists.
    pub(crate) fn new(strict: bool) -> TxList {
        TxList { strict, txs: TxSortedMap::new(), costcap: U256::ZERO, gascap: 0 }
    }

    /// Overlaps returns whether the transaction specified has the same nonce as one already
    /// contained within the list.
    pub(crate) fn overlaps(&self, tx: &Transaction) -> bool {
        self.txs.get(tx.nonce()).is_some()
    }

    /// Add tries to insert a new transaction into the list, returning whether the transaction
    /// was accepted, and if yes, any previous transaction it replaced.
    ///
    /// If the new transaction is accepted into the list, the lists' cost and gas thresholds are
    /// also potentially updated.
    pub(crate) fn add(&mut self, tx: Tx, price_bump: u64) -> (bool, Option<Tx>) {
        // If there's an older better transaction, abort
        let old = self.txs.get(tx.nonce()).cloned();
        if let Some(old) = &old {
            // threshold = oldGP * (100 + priceBump) / 100
            let a = quorum_common::ruint::aliases::U512::from(100u64.wrapping_add(price_bump)) * quorum_common::ruint::aliases::U512::from(old.gas_price());
            let threshold = a / quorum_common::ruint::aliases::U512::from(100u64);
            // Have to ensure that the new gas price is higher than the old gas price as well as
            // checking the percentage threshold to ensure that this is accurate for low
            // (Wei-level) gas price replacements
            let below_threshold = if threshold > quorum_common::ruint::aliases::U512::from(U256::MAX) {
                true // the threshold exceeds every 256 bit price
            } else {
                let t = U256::from_limbs([threshold.as_limbs()[0], threshold.as_limbs()[1], threshold.as_limbs()[2], threshold.as_limbs()[3]]);
                tx.gas_price_int_cmp(&t) == Ordering::Less
            };
            if old.gas_price_cmp(&tx) != Ordering::Less || below_threshold {
                return (false, None);
            }
        }
        // Otherwise overwrite the old transaction with the current one
        let cost = tx.cost();
        let gas = tx.gas();
        self.txs.put(tx);
        if self.costcap < cost {
            self.costcap = cost;
        }
        if self.gascap < gas {
            self.gascap = gas;
        }
        (true, old)
    }

    /// Forward removes all transactions from the list with a nonce lower than the provided
    /// threshold. Every removed transaction is returned for any post-removal maintenance.
    pub(crate) fn forward(&mut self, threshold: u64) -> Vec<Tx> {
        self.txs.forward(threshold)
    }

    /// Filter removes all transactions from the list with a cost or gas limit higher than the
    /// provided thresholds. Every removed transaction is returned for any post-removal
    /// maintenance. Strict-mode invalidated transactions are also returned.
    ///
    /// This method uses the cached costcap and gascap to quickly decide if there's even a point
    /// in calculating all the costs or if the balance covers all. If the threshold is lower
    /// than the costgas cap, the caps will be reset to a new high after removing the newly
    /// invalidated transactions.
    pub(crate) fn filter(&mut self, cost_limit: &U256, gas_limit: u64) -> (Vec<Tx>, Vec<Tx>) {
        // If all transactions are below the threshold, short circuit
        if self.costcap <= *cost_limit && self.gascap <= gas_limit {
            return (Vec::new(), Vec::new());
        }
        self.costcap = *cost_limit; // Lower the caps to the thresholds
        self.gascap = gas_limit;

        // Filter out all the transactions above the account's funds
        let removed = self.txs.filter_reheap(|tx| tx.gas() > gas_limit || tx.cost() > *cost_limit);

        if removed.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let mut invalids = Vec::new();
        // If the list was strict, filter anything above the lowest nonce
        if self.strict {
            let mut lowest = u64::MAX;
            for tx in &removed {
                let nonce = tx.nonce();
                if lowest > nonce {
                    lowest = nonce;
                }
            }
            invalids = self.txs.filter(|tx| tx.nonce() > lowest);
        }
        self.txs.reheap();
        (removed, invalids)
    }

    /// Cap places a hard limit on the number of items, returning all transactions exceeding
    /// that limit.
    pub(crate) fn cap(&mut self, threshold: usize) -> Vec<Tx> {
        self.txs.cap(threshold)
    }

    /// Remove deletes a transaction from the maintained list, returning whether the transaction
    /// was found, and also returning any transaction invalidated due to the deletion (strict
    /// mode only).
    pub(crate) fn remove(&mut self, tx: &Transaction) -> (bool, Vec<Tx>) {
        // Remove the transaction from the set
        let nonce = tx.nonce();
        if !self.txs.remove(nonce) {
            return (false, Vec::new());
        }
        // In strict mode, filter out non-executable transactions
        if self.strict {
            return (true, self.txs.filter_reheap(|tx| tx.nonce() > nonce));
        }
        (true, Vec::new())
    }

    /// Ready retrieves a sequentially increasing list of transactions starting at the provided
    /// nonce that is ready for processing. The returned transactions will be removed from the
    /// list.
    ///
    /// Note, all transactions with nonces lower than start will also be returned to prevent
    /// getting into and invalid state. This is not something that should ever happen but better
    /// to be self correcting than failing!
    pub(crate) fn ready(&mut self, start: u64) -> Vec<Tx> {
        self.txs.ready(start)
    }

    /// Len returns the length of the transaction list.
    pub(crate) fn len(&self) -> usize {
        self.txs.len()
    }

    /// Empty returns whether the list of transactions is empty or not.
    pub(crate) fn empty(&self) -> bool {
        self.len() == 0
    }

    /// Flatten creates a nonce-sorted slice of transactions based on the loosely sorted
    /// internal representation. The result of the sorting is cached in case it's requested
    /// again before any modifications are made to the contents.
    pub(crate) fn flatten(&mut self) -> Vec<Tx> {
        self.txs.flatten()
    }

    /// LastElement returns the last element of a flattened list, thus, the transaction with the
    /// highest nonce
    pub(crate) fn last_element(&mut self) -> Tx {
        self.txs.last_element()
    }
}

/// priceHeap is a heap.Interface implementation over transactions for retrieving price-sorted
/// transactions to discard when the pool fills up.
#[derive(Default)]
pub(crate) struct PriceHeap(pub(crate) Vec<Tx>);

impl Interface for PriceHeap {
    type Item = Tx;
    fn len(&self) -> usize {
        self.0.len()
    }

    fn less(&self, i: usize, j: usize) -> bool {
        // Sort primarily by price, returning the cheaper one
        match self.0[i].gas_price_cmp(&self.0[j]) {
            Ordering::Less => return true,
            Ordering::Greater => return false,
            Ordering::Equal => {}
        }
        // If the prices match, stabilize via nonces (high nonce is worse)
        self.0[i].nonce() > self.0[j].nonce()
    }

    fn swap(&mut self, i: usize, j: usize) {
        self.0.swap(i, j)
    }

    fn push(&mut self, x: Tx) {
        self.0.push(x)
    }

    fn pop(&mut self) -> Tx {
        self.0.pop().expect("pop of empty price heap")
    }
}

/// txPricedList is a price-sorted heap to allow operating on transactions pool contents in a
/// price-incrementing way. It's built opon the all transactions in txpool but only interested
/// in the remote part. It means only remote transactions will be considered for tracking,
/// sorting, eviction, etc.
pub(crate) struct TxPricedList {
    /// Pointer to the map of all transactions
    all: Arc<TxLookup>,
    /// Heap of prices of all the stored **remote** transactions
    remotes: PriceHeap,
    /// Number of stale price points to (re-heap trigger)
    pub(crate) stales: isize,
}

impl TxPricedList {
    /// newTxPricedList creates a new price-sorted transaction heap.
    pub(crate) fn new(all: Arc<TxLookup>) -> TxPricedList {
        TxPricedList { all, remotes: PriceHeap::default(), stales: 0 }
    }

    /// Put inserts a new transaction into the heap.
    pub(crate) fn put(&mut self, tx: Tx, local: bool) {
        if local {
            return;
        }
        heap::push(&mut self.remotes, tx);
    }

    /// Removed notifies the prices transaction list that an old transaction dropped from the
    /// pool. The list will just keep a counter of stale objects and update the heap if a large
    /// enough ratio of transactions go stale.
    pub(crate) fn removed(&mut self, count: usize) {
        // Bump the stale counter, but exit if still too low (< 25%)
        self.stales += count as isize;
        if self.stales <= (self.remotes.0.len() / 4) as isize {
            return;
        }
        // Seems we've reached a critical number of stale transactions, reheap
        self.reheap();
    }

    /// Cap finds all the transactions below the given price threshold, drops them from the
    /// priced list and returns them for further removal from the entire pool.
    ///
    /// Note: only remote transactions will be considered for eviction.
    pub(crate) fn cap(&mut self, threshold: &U256) -> Vec<Tx> {
        let mut drop = Vec::with_capacity(128); // Remote underpriced transactions to drop
        while !self.remotes.0.is_empty() {
            // Discard stale transactions if found during cleanup
            let cheapest = self.remotes.0[0].clone();
            if self.all.get_remote(&cheapest.hash()).is_none() {
                // Removed or migrated
                heap::pop(&mut self.remotes);
                self.stales -= 1;
                continue;
            }
            // Stop the discards if we've reached the threshold
            if cheapest.gas_price_int_cmp(threshold) != Ordering::Less {
                break;
            }
            heap::pop(&mut self.remotes);
            drop.push(cheapest);
        }
        drop
    }

    /// Underpriced checks whether a transaction is cheaper than (or as cheap as) the lowest
    /// priced (remote) transaction currently being tracked.
    pub(crate) fn underpriced(&mut self, tx: &Transaction) -> bool {
        // Discard stale price points if found at the heap start
        while !self.remotes.0.is_empty() {
            let head = &self.remotes.0[0];
            if self.all.get_remote(&head.hash()).is_none() {
                // Removed or migrated
                self.stales -= 1;
                heap::pop(&mut self.remotes);
                continue;
            }
            break;
        }
        // Check if the transaction is underpriced or not
        if self.remotes.0.is_empty() {
            return false; // There is no remote transaction at all.
        }
        // If the remote transaction is even cheaper than the cheapest one tracked locally,
        // reject it.
        let cheapest = &self.remotes.0[0];
        cheapest.gas_price_cmp(tx) != Ordering::Less
    }

    /// Discard finds a number of most underpriced transactions, removes them from the priced
    /// list and returns them for further removal from the entire pool.
    ///
    /// Note local transaction won't be considered for eviction.
    pub(crate) fn discard(&mut self, slots: isize, force: bool) -> (Vec<Tx>, bool) {
        let mut slots = slots;
        let mut drop = Vec::new(); // Remote underpriced transactions to drop
        while !self.remotes.0.is_empty() && slots > 0 {
            // Discard stale transactions if found during cleanup
            let tx = heap::pop(&mut self.remotes);
            if self.all.get_remote(&tx.hash()).is_none() {
                // Removed or migrated
                self.stales -= 1;
                continue;
            }
            // Non stale transaction found, discard it
            slots -= num_slots(&tx) as isize;
            drop.push(tx);
        }
        // If we still can't make enough room for the new transaction
        if slots > 0 && !force {
            for tx in drop {
                heap::push(&mut self.remotes, tx);
            }
            return (Vec::new(), false);
        }
        (drop, true)
    }

    /// Tests: the number of remote transactions in the heap (`pool.priced.remotes.Len()`).
    #[cfg(test)]
    pub(crate) fn remotes_len(&self) -> usize {
        self.remotes.0.len()
    }

    /// Reheap forcibly rebuilds the heap based on the current remote transaction set.
    pub(crate) fn reheap(&mut self) {
        let mut reheap = PriceHeap(Vec::with_capacity(self.all.remote_count()));

        self.stales = 0;
        self.all.range(
            |_hash: &Hash, tx: &Tx, _local: bool| {
                reheap.0.push(tx.clone());
                true
            },
            false,
            true,
        ); // Only iterate remotes
        heap::init(&mut reheap);
        self.remotes = reheap;
    }
}
