//! Port of `eth/downloader/resultstore.go`: tracks the download progress of fetch results and
//! delivers (finished) results.

use super::error::{ErrKind, Error};
use super::queue::FetchResult;
use quorum_types::Header;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, RwLock};

struct Inner {
    /// Downloaded but not yet delivered fetch results
    items: Vec<Option<Arc<FetchResult>>>,
    /// Offset of the first cached fetch result in the block chain
    result_offset: u64,
    /// The limit up to which we _want_ to fill the results. If blocks are large, we want to
    /// limit the results to less than the number of available slots, and maybe only fill 1024
    /// out of 8192 possible places. The queue will, at certain times, recalibrate this index.
    throttle_threshold: u64,
}

/// Go `resultStore`.
pub struct ResultStore {
    inner: RwLock<Inner>,
    /// Internal index of first non-completed entry. If all items are complete, this will equal
    /// length(items), so *important*: is not safe to use for indexing without checking against
    /// length
    index_incomplete: AtomicI32,
}

impl ResultStore {
    /// Go `newResultStore`.
    pub fn new(size: usize) -> ResultStore {
        ResultStore {
            inner: RwLock::new(Inner { items: vec![None; size], result_offset: 0, throttle_threshold: size as u64 }),
            index_incomplete: AtomicI32::new(0),
        }
    }

    /// Replaces the contents by a new empty store of the given size (Go assigns
    /// `newResultStore(size)` to the queue's `resultCache`).
    pub fn reset(&self, size: usize) {
        let mut g = self.inner.write().unwrap();
        *g = Inner { items: vec![None; size], result_offset: 0, throttle_threshold: size as u64 };
        self.index_incomplete.store(0, Ordering::SeqCst);
    }

    /// Go `SetThrottleThreshold`: updates the throttling threshold based on the requested limit
    /// and the total queue capacity. It returns the (possibly capped) threshold.
    pub fn set_throttle_threshold(&self, mut threshold: u64) -> u64 {
        let mut g = self.inner.write().unwrap();
        let limit = g.items.len() as u64;
        if threshold >= limit {
            threshold = limit;
        }
        g.throttle_threshold = threshold;
        g.throttle_threshold
    }

    /// Go `AddFetch`: adds a header for body/receipt fetching. This is used when the queue
    /// wants to reserve headers for fetching.
    ///
    /// Returns `(stale, throttled, item, err)`:
    /// * stale: this item is already passed, and should not be requested again
    /// * throttled: the store is at capacity, this particular header is not prio now
    /// * item: the result to store data into
    /// * err: any error that occurred
    pub fn add_fetch(&self, header: &Arc<Header>, fast_sync: bool) -> (bool, bool, Option<Arc<FetchResult>>, Option<Error>) {
        let mut g = self.inner.write().unwrap();
        let (item, index, stale, throttled, err) = g.get_fetch_result(header_number(header));
        if err.is_some() || stale || throttled {
            return (stale, throttled, item, err);
        }
        let item = match item {
            Some(i) => i,
            None => {
                let i = Arc::new(FetchResult::new(header.clone(), fast_sync));
                g.items[index as usize] = Some(i.clone());
                i
            }
        };
        (stale, throttled, Some(item), err)
    }

    /// Go `GetDeliverySlot`: the fetchResult for the given header. If the 'stale' flag is true,
    /// that means the header has already been delivered 'upstream'. This method does not
    /// bubble up the 'throttle' flag, since it's moot at the point in time when the item is
    /// downloaded and ready for delivery.
    pub fn get_delivery_slot(&self, header_number: u64) -> (Option<Arc<FetchResult>>, bool, Option<Error>) {
        let g = self.inner.read().unwrap();
        let (res, _, stale, _, err) = g.get_fetch_result(header_number);
        (res, stale, err)
    }

    /// Go `HasCompletedItems`: whether there are processable items available. This method is
    /// cheaper than countCompleted.
    pub fn has_completed_items(&self) -> bool {
        let g = self.inner.read().unwrap();
        if g.items.is_empty() {
            return false;
        }
        matches!(&g.items[0], Some(item) if item.all_done())
    }

    /// Go `countCompleted`: the number of items ready for delivery, stopping at the first
    /// non-complete item. The method assumes (at least) the read lock is held.
    fn count_completed(&self, g: &Inner) -> i32 {
        // We iterate from the already known complete point, and see if any more has completed
        // since last count
        let mut index = self.index_incomplete.load(Ordering::SeqCst);
        loop {
            if index >= g.items.len() as i32 {
                break;
            }
            match &g.items[index as usize] {
                Some(r) if r.all_done() => index += 1,
                _ => break,
            }
        }
        self.index_incomplete.store(index, Ordering::SeqCst);
        index
    }

    #[cfg(test)]
    pub(super) fn completed_count_for_test(&self) -> i32 {
        let g = self.inner.read().unwrap();
        self.count_completed(&g)
    }

    /// Go `GetCompleted`: the next batch of completed fetchResults.
    pub fn get_completed(&self, mut limit: usize) -> Vec<Arc<FetchResult>> {
        let mut g = self.inner.write().unwrap();
        let completed = self.count_completed(&g) as usize;
        if limit > completed {
            limit = completed;
        }
        let results: Vec<Arc<FetchResult>> = g.items[..limit].iter().map(|i| i.clone().expect("completed item")).collect();

        // Delete the results from the cache and clear the tail.
        let len = g.items.len();
        g.items.rotate_left(limit);
        for i in len - limit..len {
            g.items[i] = None;
        }
        // Advance the expected block number of the first cache entry
        g.result_offset += limit as u64;
        self.index_incomplete.fetch_add(-(limit as i32), Ordering::SeqCst);
        results
    }

    /// Go `Prepare`: initialises the offset with the given block number.
    pub fn prepare(&self, offset: u64) {
        let mut g = self.inner.write().unwrap();
        if g.result_offset < offset {
            g.result_offset = offset;
        }
    }
}

fn header_number(h: &Header) -> u64 {
    crate::protocols::eth::header_number(h)
}

impl Inner {
    /// Go `getFetchResult`: the fetchResult corresponding to the given item, and the index
    /// where the result is stored.
    #[allow(clippy::type_complexity)]
    fn get_fetch_result(&self, header_number: u64) -> (Option<Arc<FetchResult>>, i64, bool, bool, Option<Error>) {
        let index = header_number as i64 - self.result_offset as i64;
        let throttle = index >= self.throttle_threshold as i64;
        let stale = index < 0;

        if index >= self.items.len() as i64 {
            let err = Error::wrap(
                ErrKind::InvalidChain,
                format!(
                    "index allocation went beyond available resultStore space (index [{}] = header [{}] - resultOffset [{}], len(resultStore) = {}",
                    index,
                    header_number,
                    self.result_offset,
                    self.items.len()
                ),
            );
            return (None, index, stale, throttle, Some(err));
        }
        if stale {
            return (None, index, stale, throttle, None);
        }
        (self.items[index as usize].clone(), index, stale, throttle, None)
    }
}
