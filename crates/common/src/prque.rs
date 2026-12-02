//! Port of `common/prque`: the priority queue (`prque.go`), its stack storage
//! (`sstack.go`) and the lazy priority queue (`lazyqueue.go`).
//!
//! The heap algorithm is Go's `container/heap` (see [`crate::heap`]), so pop order among
//! equal priorities and the sequence of `setIndex` callbacks are identical to Go.

use crate::heap::{self, Interface};
use crate::mclock::{AbsTime, Clock};
use crate::duration::Duration;
use std::sync::{Arc, Mutex};

/// Go `blockSize`: number of items per stack block.
pub const BLOCK_SIZE: usize = 4096;

/// Go `item`: a value with its priority.
#[derive(Debug, Clone)]
pub struct Item<T> {
    pub value: T,
    pub priority: i64,
}

/// Go `SetIndexCallback`: invoked with the item's value and its new heap index (-1 when it
/// leaves the queue).
pub type SetIndexCallback<T> = Box<dyn FnMut(&T, isize) + Send>;

/// Go `sstack`: block based stack that backs the heap.
pub struct Sstack<T> {
    set_index: Option<SetIndexCallback<T>>,
    size: usize,
    capacity: usize,
    offset: isize,
    wrap_around: bool,
    blocks: Vec<Vec<Option<Item<T>>>>,
    active: usize, // index into blocks
}

fn new_block<T>() -> Vec<Option<Item<T>>> {
    let mut b = Vec::with_capacity(BLOCK_SIZE);
    b.resize_with(BLOCK_SIZE, || None);
    b
}

impl<T> Sstack<T> {
    /// Go `newSstack`.
    pub fn new(set_index: Option<SetIndexCallback<T>>, wrap_around: bool) -> Self {
        Sstack { set_index, size: 0, capacity: BLOCK_SIZE, offset: 0, wrap_around, blocks: vec![new_block()], active: 0 }
    }

    /// Go `sstack.Len`.
    pub fn len(&self) -> usize {
        self.size
    }

    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    /// Go `sstack.Reset`: discards all items (without `setIndex` calls) and resets to a
    /// non-wrap-around stack with the same callback.
    pub fn reset(&mut self) {
        let cb = self.set_index.take();
        *self = Sstack::new(cb, false);
    }

    fn at(&self, i: usize) -> &Item<T> {
        self.blocks[i / BLOCK_SIZE][i % BLOCK_SIZE].as_ref().expect("sstack slot")
    }

    /// Priority of the top (heap root) element: Go `blocks[0][0].priority`.
    pub fn top_priority(&self) -> i64 {
        self.blocks[0][0].as_ref().expect("empty queue").priority
    }

    fn top(&self) -> &Item<T> {
        self.blocks[0][0].as_ref().expect("empty queue")
    }
}

impl<T> Interface for Sstack<T> {
    type Item = Item<T>;

    fn len(&self) -> usize {
        self.size
    }

    fn less(&self, i: usize, j: usize) -> bool {
        let (a, b) = (self.at(i).priority, self.at(j).priority);
        if self.wrap_around {
            return a.wrapping_sub(b) > 0;
        }
        a > b
    }

    fn swap(&mut self, i: usize, j: usize) {
        let (ib, io, jb, jo) = (i / BLOCK_SIZE, i % BLOCK_SIZE, j / BLOCK_SIZE, j % BLOCK_SIZE);
        if let Some(cb) = self.set_index.as_mut() {
            // Go order: the item at j learns index i first, then the item at i learns j.
            let a = self.blocks[jb][jo].as_ref().expect("sstack slot");
            cb(&a.value, i as isize);
            let b = self.blocks[ib][io].as_ref().expect("sstack slot");
            cb(&b.value, j as isize);
        }
        if ib == jb {
            self.blocks[ib].swap(io, jo);
        } else {
            let (lo, hi, lo_o, hi_o) = if ib < jb { (ib, jb, io, jo) } else { (jb, ib, jo, io) };
            let (left, right) = self.blocks.split_at_mut(hi);
            std::mem::swap(&mut left[lo][lo_o], &mut right[0][hi_o]);
        }
    }

    fn push(&mut self, data: Item<T>) {
        if self.size == self.capacity {
            self.blocks.push(new_block());
            self.active = self.blocks.len() - 1;
            self.capacity += BLOCK_SIZE;
            self.offset = 0;
        } else if self.offset == BLOCK_SIZE as isize {
            self.active = self.size / BLOCK_SIZE;
            self.offset = 0;
        }
        if let Some(cb) = self.set_index.as_mut() {
            cb(&data.value, self.size as isize);
        }
        self.blocks[self.active][self.offset as usize] = Some(data);
        self.offset += 1;
        self.size += 1;
    }

    fn pop(&mut self) -> Item<T> {
        self.size -= 1;
        self.offset -= 1;
        if self.offset < 0 {
            self.offset = BLOCK_SIZE as isize - 1;
            self.active = self.size / BLOCK_SIZE;
        }
        let res = self.blocks[self.active][self.offset as usize].take().expect("sstack pop of empty slot");
        if let Some(cb) = self.set_index.as_mut() {
            cb(&res.value, -1);
        }
        res
    }
}

/// Go `prque.Prque`: a priority queue (max-priority first) with an optional index callback.
pub struct Prque<T> {
    cont: Sstack<T>,
}

impl<T> Prque<T> {
    /// Go `prque.New`: creates a new priority queue.
    pub fn new(set_index: Option<SetIndexCallback<T>>) -> Self {
        Prque { cont: Sstack::new(set_index, false) }
    }

    /// Go `prque.NewWrapAround`: creates a priority queue whose priorities are compared with
    /// wrap-around (`a-b > 0` on `int64`).
    pub fn new_wrap_around(set_index: Option<SetIndexCallback<T>>) -> Self {
        Prque { cont: Sstack::new(set_index, true) }
    }

    /// Go `Push`: inserts a value into the priority queue.
    pub fn push(&mut self, data: T, priority: i64) {
        heap::push(&mut self.cont, Item { value: data, priority });
    }

    /// Go `Peek`: the value with the greatest priority and its priority, without removing it.
    /// Panics when the queue is empty (Go dereferences a nil item).
    pub fn peek(&self) -> (&T, i64) {
        let item = self.cont.top();
        (&item.value, item.priority)
    }

    /// Go `Pop`: removes the value with the greatest priority. Panics when empty.
    pub fn pop(&mut self) -> (T, i64) {
        let item = heap::pop(&mut self.cont);
        (item.value, item.priority)
    }

    /// Non-panicking variant of [`Prque::pop`].
    pub fn try_pop(&mut self) -> Option<(T, i64)> {
        if self.cont.is_empty() {
            None
        } else {
            Some(self.pop())
        }
    }

    /// Go `PopItem`: removes the value with the greatest priority, discarding the priority.
    pub fn pop_item(&mut self) -> T {
        heap::pop(&mut self.cont).value
    }

    /// Go `Remove`: removes the element at heap index `i` (as maintained through the
    /// `setIndex` callback). Negative indexes return `None`. (Go returns the internal item
    /// wrapper here; this returns the removed value.)
    pub fn remove(&mut self, i: isize) -> Option<T> {
        if i < 0 {
            return None;
        }
        Some(heap::remove(&mut self.cont, i as usize).value)
    }

    /// Go `Empty`.
    pub fn is_empty(&self) -> bool {
        self.cont.len() == 0
    }

    /// Go `Size`.
    pub fn len(&self) -> usize {
        self.cont.len()
    }

    /// Go `Reset`: clears the queue. Like Go, the queue is recreated as a regular
    /// (non-wrap-around) queue with the same callback.
    pub fn reset(&mut self) {
        let cb = self.cont.set_index.take();
        *self = Prque::new(cb);
    }
}

// ---------------------------------------------------------------------------------------
// LazyQueue
// ---------------------------------------------------------------------------------------

/// Go `PriorityCallback`: the actual priority of an item.
pub type PriorityCallback<T> = Box<dyn FnMut(&T) -> i64 + Send>;
/// Go `MaxPriorityCallback`: an estimated maximum priority of an item until the given time.
pub type MaxPriorityCallback<T> = Box<dyn FnMut(&T, AbsTime) -> i64 + Send>;

/// Go `prque.LazyQueue`: a priority queue whose priorities change over time. Items are
/// stored with an upper estimate of their priority that is refreshed periodically; the exact
/// priority is only evaluated for the items that could be the maximum.
///
/// Not safe for concurrent use; wrap it in a `Mutex` like the Go callers do.
pub struct LazyQueue<T> {
    clock: Arc<dyn Clock>,
    queue: [Sstack<T>; 2],
    pop_queue: Sstack<T>,
    period: Duration,
    max_until: AbsTime,
    index_offset: isize,
    set_index: Arc<Mutex<SetIndexCallback<T>>>,
    priority: PriorityCallback<T>,
    max_priority: MaxPriorityCallback<T>,
    last_refresh1: AbsTime,
    last_refresh2: AbsTime,
}

impl<T: 'static> LazyQueue<T> {
    /// Go `NewLazyQueue`. `set_index` is required (Go calls it unconditionally).
    pub fn new(
        set_index: SetIndexCallback<T>,
        priority: PriorityCallback<T>,
        max_priority: MaxPriorityCallback<T>,
        clock: Arc<dyn Clock>,
        refresh_period: Duration,
    ) -> Self {
        let set_index = Arc::new(Mutex::new(set_index));
        let now = clock.now();
        let [q0, q1] = Self::new_queues(&set_index);
        let mut q = LazyQueue {
            clock,
            queue: [q0, q1],
            pop_queue: Sstack::new(None, false),
            period: refresh_period,
            max_until: AbsTime(0),
            index_offset: 0,
            set_index,
            priority,
            max_priority,
            last_refresh1: now,
            last_refresh2: now,
        };
        let now = q.clock.now();
        q.refresh(now);
        q
    }

    /// Go `setIndex0` / `setIndex1` wrapped into the two sstacks.
    fn new_queues(set_index: &Arc<Mutex<SetIndexCallback<T>>>) -> [Sstack<T>; 2] {
        let s0 = set_index.clone();
        let s1 = set_index.clone();
        let cb0: SetIndexCallback<T> = Box::new(move |data, index| {
            let mut f = s0.lock().unwrap();
            if index == -1 {
                f(data, -1)
            } else {
                f(data, index + index)
            }
        });
        let cb1: SetIndexCallback<T> = Box::new(move |data, index| {
            let mut f = s1.lock().unwrap();
            f(data, index + index + 1)
        });
        [Sstack::new(Some(cb0), false), Sstack::new(Some(cb1), false)]
    }

    /// Go `Reset`: drops all items.
    pub fn reset(&mut self) {
        self.queue = Self::new_queues(&self.set_index);
    }

    /// Go `Refresh`: should be called periodically; rebuilds the queue with fresh priority
    /// estimates when enough time has elapsed.
    pub fn refresh_if_due(&mut self) {
        let now = self.clock.now();
        while Duration(now.0.wrapping_sub(self.last_refresh2.0)) >= self.period * 2 {
            self.refresh(now);
            self.last_refresh2 = self.last_refresh1;
            self.last_refresh1 = now;
        }
    }

    fn refresh(&mut self, now: AbsTime) {
        self.max_until = now.add(self.period);
        while self.queue[0].len() != 0 {
            let v = heap::pop(&mut self.queue[0]).value;
            self.push(v);
        }
        self.queue.swap(0, 1);
        self.index_offset = 1 - self.index_offset;
        self.max_until = AbsTime(self.max_until.0.wrapping_add(self.period.0));
    }

    /// Go `Push`: adds an item with its estimated maximum priority.
    pub fn push(&mut self, data: T) {
        let p = (self.max_priority)(&data, self.max_until);
        heap::push(&mut self.queue[1], Item { value: data, priority: p });
    }

    /// Go `Update`: re-inserts the item at `index` (as reported through `set_index`) so its
    /// estimate is recomputed. Panics when `index < 0` (Go then pushes a nil item).
    pub fn update(&mut self, index: isize) {
        let v = self.remove(index).expect("LazyQueue::update: item is not in the queue");
        self.push(v);
    }

    /// Go `Pop`: removes and returns the item with the highest actual priority and that
    /// priority; `None` when the queue is empty.
    pub fn pop(&mut self) -> Option<(T, i64)> {
        let mut res = None;
        self.multi_pop(|_, data, pri| {
            res = Some((data, pri));
            false
        });
        res
    }

    fn peek_index(&self) -> isize {
        if self.queue[0].len() != 0 {
            if self.queue[1].len() != 0 && self.queue[1].top_priority() > self.queue[0].top_priority() {
                return 1;
            }
            return 0;
        }
        if self.queue[1].len() != 0 {
            return 1;
        }
        -1
    }

    /// Go `MultiPop`: pops items in priority order and passes them to `callback` until it
    /// returns false. The callback receives the queue so it may push items back.
    pub fn multi_pop<F: FnMut(&mut Self, T, i64) -> bool>(&mut self, mut callback: F) {
        let mut next_index = self.peek_index();
        while next_index != -1 {
            let data = heap::pop(&mut self.queue[next_index as usize]).value;
            let pri = (self.priority)(&data);
            heap::push(&mut self.pop_queue, Item { value: data, priority: pri });
            next_index = self.peek_index();
            while self.pop_queue.len() != 0
                && (next_index == -1 || self.queue[next_index as usize].top_priority() < self.pop_queue.top_priority())
            {
                let i = heap::pop(&mut self.pop_queue);
                if !callback(self, i.value, i.priority) {
                    while self.pop_queue.len() != 0 {
                        let v = heap::pop(&mut self.pop_queue).value;
                        self.push(v);
                    }
                    return;
                }
                next_index = self.peek_index(); // re-check because callback is allowed to push items back
            }
        }
    }

    /// Go `PopItem`.
    pub fn pop_item(&mut self) -> Option<T> {
        self.pop().map(|(v, _)| v)
    }

    /// Go `Remove`: removes the item at `index` (as reported through `set_index`); negative
    /// indexes return `None`.
    pub fn remove(&mut self, index: isize) -> Option<T> {
        if index < 0 {
            return None;
        }
        let which = ((index & 1) ^ self.index_offset) as usize;
        Some(heap::remove(&mut self.queue[which], (index >> 1) as usize).value)
    }

    /// Go `Empty`.
    pub fn is_empty(&self) -> bool {
        self.queue[0].len() == 0 && self.queue[1].len() == 0
    }

    /// Go `Size`.
    pub fn len(&self) -> usize {
        self.queue[0].len() + self.queue[1].len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mclock::Simulated;
    use std::collections::HashMap;

    /// Go `sort.Sort` stand-in over `heap::Interface` (heap sort; ascending by `less`).
    fn sort<H: Interface>(h: &mut H) {
        fn sift_down<H: Interface>(h: &mut H, mut lo: usize, hi: usize) {
            let mut root = lo;
            loop {
                let mut child = 2 * root + 1;
                if child >= hi {
                    return;
                }
                if child + 1 < hi && h.less(child, child + 1) {
                    child += 1;
                }
                if !h.less(root, child) {
                    return;
                }
                h.swap(root, child);
                root = child;
                lo = root;
                let _ = lo;
            }
        }
        let n = h.len();
        for i in (0..n / 2).rev() {
            sift_down(h, i, n);
        }
        for i in (0..n).rev() {
            h.swap(0, i);
            sift_down(h, 0, i);
        }
    }

    // simple deterministic xorshift generator replacing math/rand
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn int63(&mut self) -> i64 {
            (self.next() >> 1) as i64
        }
        fn intn(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    // ---- sstack_test.go ----

    #[test]
    fn sstack_push_pop() {
        let mut rng = Rng(0x9e3779b97f4a7c15);
        let size = 16 * BLOCK_SIZE;
        let data: Vec<(u64, i64)> = (0..size).map(|_| (rng.next(), rng.int63())).collect();
        let mut stack: Sstack<u64> = Sstack::new(None, false);
        for _rep in 0..2 {
            let mut secs = vec![];
            for (i, d) in data.iter().enumerate() {
                Interface::push(&mut stack, Item { value: d.0, priority: d.1 });
                if i % 2 == 0 {
                    let it = Interface::pop(&mut stack);
                    secs.push((it.value, it.priority));
                }
            }
            let mut rest = vec![];
            while stack.len() > 0 {
                let it = Interface::pop(&mut stack);
                rest.push((it.value, it.priority));
            }
            for i in 0..size {
                if i % 2 == 0 {
                    assert_eq!(data[i], secs[i / 2], "push/pop mismatch");
                }
                if i % 2 == 1 {
                    assert_eq!(data[i], rest[rest.len() - i / 2 - 1], "push/pop mismatch");
                }
            }
        }
    }

    #[test]
    fn sstack_sort() {
        let mut rng = Rng(12345);
        let size = 16 * BLOCK_SIZE;
        let data: Vec<(u64, i64)> = (0..size).map(|i| (rng.next(), i as i64)).collect();
        let mut stack: Sstack<u64> = Sstack::new(None, false);
        for d in &data {
            Interface::push(&mut stack, Item { value: d.0, priority: d.1 });
        }
        // Sort and pop the stack contents (should reverse the order)
        sort(&mut stack);
        for val in &data {
            let out = Interface::pop(&mut stack);
            assert_eq!((out.value, out.priority), *val, "push/pop mismatch after sort");
        }
    }

    #[test]
    fn sstack_reset() {
        let mut rng = Rng(777);
        let size = 16 * BLOCK_SIZE;
        let data: Vec<(u64, i64)> = (0..size).map(|_| (rng.next(), rng.int63())).collect();
        let mut stack: Sstack<u64> = Sstack::new(None, false);
        for _rep in 0..2 {
            let mut secs = vec![];
            for (i, d) in data.iter().enumerate() {
                Interface::push(&mut stack, Item { value: d.0, priority: d.1 });
                if i % 2 == 0 {
                    let it = Interface::pop(&mut stack);
                    secs.push((it.value, it.priority));
                }
            }
            stack.reset();
            assert_eq!(stack.len(), 0, "stack not empty after reset");
            for i in 0..size {
                if i % 2 == 0 {
                    assert_eq!(data[i], secs[i / 2]);
                }
            }
        }
    }

    // ---- prque_test.go ----

    fn perm(rng: &mut Rng, n: usize) -> Vec<usize> {
        let mut p: Vec<usize> = (0..n).collect();
        for i in (1..n).rev() {
            let j = rng.intn(i + 1);
            p.swap(i, j);
        }
        p
    }

    #[test]
    fn prque_order() {
        let mut rng = Rng(42);
        let size = 16 * BLOCK_SIZE;
        let prio = perm(&mut rng, size);
        let data: Vec<u64> = (0..size).map(|_| rng.next()).collect();
        let mut queue: Prque<u64> = Prque::new(None);
        for _rep in 0..2 {
            for i in 0..size {
                queue.push(data[i], prio[i] as i64);
                assert_eq!(queue.len(), i + 1, "queue size mismatch");
            }
            let mut dict: HashMap<i64, u64> = (0..size).map(|i| (prio[i] as i64, data[i])).collect();
            let mut prev = size as i64 + 1;
            while !queue.is_empty() {
                let (val, p) = queue.pop();
                assert!(p <= prev, "invalid priority order: {p} after {prev}");
                prev = p;
                assert_eq!(val, dict[&p], "push/pop mismatch");
                dict.remove(&p);
            }
        }
    }

    #[test]
    fn prque_reset() {
        let mut rng = Rng(4242);
        let size = 16 * BLOCK_SIZE;
        let prio = perm(&mut rng, size);
        let data: Vec<u64> = (0..size).map(|_| rng.next()).collect();
        let mut queue: Prque<u64> = Prque::new(None);
        for _rep in 0..2 {
            for i in 0..size {
                queue.push(data[i], prio[i] as i64);
                assert_eq!(queue.len(), i + 1);
            }
            let mut dict: HashMap<i64, u64> = (0..size).map(|i| (prio[i] as i64, data[i])).collect();
            let mut prev = size as i64 + 1;
            for _ in 0..size / 2 {
                let (val, p) = queue.pop();
                assert!(p <= prev);
                prev = p;
                assert_eq!(val, dict[&p]);
                dict.remove(&p);
            }
            queue.reset();
            assert!(queue.is_empty(), "priority queue not empty after reset");
        }
    }

    #[test]
    fn prque_basic_semantics() {
        let mut q: Prque<&str> = Prque::new(None);
        assert!(q.try_pop().is_none());
        q.push("a", 1);
        q.push("b", 3);
        q.push("c", 2);
        assert_eq!(q.peek(), (&"b", 3));
        assert_eq!(q.pop_item(), "b");
        assert_eq!(q.remove(-1), None);
        assert_eq!(q.pop(), ("c", 2));
        // wrap around: i64::MAX - (-1) overflows, so MIN is "greater" than MAX
        let mut w: Prque<u8> = Prque::new_wrap_around(None);
        w.push(1, i64::MAX);
        w.push(2, i64::MIN);
        assert_eq!(w.pop(), (2, i64::MIN));
        // Reset drops wrap-around like Go
        w.push(1, i64::MAX);
        w.push(2, i64::MIN);
        w.reset();
        w.push(1, i64::MAX);
        w.push(2, i64::MIN);
        assert_eq!(w.pop(), (1, i64::MAX));
    }

    // ---- lazyqueue_test.go ----

    struct LazyItem {
        p: i64,
        maxp: i64,
        last: AbsTime,
        index: isize,
    }

    #[test]
    fn lazy_queue() {
        const TEST_ITEMS: usize = 1000;
        const TEST_PRIORITY_STEP: i64 = 100;
        const TEST_STEPS: usize = 1_000_000;
        let test_step_period = Duration::MILLISECOND;
        let test_queue_refresh = Duration::SECOND;
        let test_avg_rate = TEST_PRIORITY_STEP as f64 / TEST_ITEMS as f64 / test_step_period.0 as f64;

        let clock = Simulated::new();
        let items: Arc<Mutex<Vec<LazyItem>>> = Arc::new(Mutex::new(
            (0..TEST_ITEMS).map(|_| LazyItem { p: 0, maxp: 0, last: AbsTime(0), index: -1 }).collect(),
        ));
        let it1 = items.clone();
        let it2 = items.clone();
        let it3 = items.clone();
        let q = LazyQueue::<usize>::new(
            Box::new(move |a, i| it1.lock().unwrap()[*a].index = i),
            Box::new(move |a| it2.lock().unwrap()[*a].p),
            Box::new(move |a, until| {
                let mut g = it3.lock().unwrap();
                let i = &mut g[*a];
                let dt = until.0 - i.last.0;
                i.maxp = i.p + (dt as f64 * test_avg_rate) as i64;
                i.maxp
            }),
            Arc::new(clock.clone()),
            test_queue_refresh,
        );
        let q = Arc::new(Mutex::new(q));

        let mut rng = Rng(2024);
        let mut max_pri = 0i64;
        {
            let mut qq = q.lock().unwrap();
            for i in 0..TEST_ITEMS {
                let p = (rng.next() % (TEST_PRIORITY_STEP as u64 * 10)) as i64;
                items.lock().unwrap()[i].p = p;
                if p > max_pri {
                    max_pri = p;
                }
                items.lock().unwrap()[i].index = -1;
                qq.push(i);
            }
        }

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (q2, clock2, stop2) = (q.clone(), clock.clone(), stop.clone());
        let handle = std::thread::spawn(move || {
            // Go: for { select { case <-clock.After(testQueueRefresh): lock; q.Refresh() ... case <-stopCh: return } }
            while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
                let rx = clock2.after(test_queue_refresh);
                loop {
                    if stop2.load(std::sync::atomic::Ordering::SeqCst) {
                        return;
                    }
                    match rx.recv_timeout(std::time::Duration::from_millis(5)) {
                        Ok(_) => {
                            q2.lock().unwrap().refresh_if_due();
                            break;
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(_) => return,
                    }
                }
            }
        });

        for _c in 0..TEST_STEPS {
            let i = rng.intn(TEST_ITEMS);
            {
                let mut qq = q.lock().unwrap();
                let (p, maxp, idx) = {
                    let mut g = items.lock().unwrap();
                    g[i].p += (rng.next() % (TEST_PRIORITY_STEP as u64 * 2 - 1)) as i64 + 1;
                    if g[i].p > max_pri {
                        max_pri = g[i].p;
                    }
                    g[i].last = clock.now();
                    (g[i].p, g[i].maxp, g[i].index)
                };
                if p > maxp {
                    qq.update(idx);
                }
                if rng.intn(100) == 0 {
                    let top = qq.pop_item().unwrap();
                    let tp = items.lock().unwrap()[top].p;
                    if tp != max_pri {
                        stop.store(true, std::sync::atomic::Ordering::SeqCst);
                        panic!("incorrect item (best known priority {max_pri}, popped {tp})");
                    }
                    qq.push(top);
                }
            }
            clock.run(test_step_period);
            clock.wait_for_timers(1);
        }
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        handle.join().unwrap();
    }

    // ---- scripted differential tests against Go ----

    use serde_json::Value;

    struct CallLog(Arc<Mutex<Vec<String>>>);
    impl CallLog {
        fn new() -> Self {
            CallLog(Arc::new(Mutex::new(Vec::new())))
        }
        /// Go idxLog.take: (count, fnv-1a 64 hex of "item," per call), then clears.
        fn take(&self) -> (usize, String) {
            let mut v = self.0.lock().unwrap();
            let mut h: u64 = 0xcbf29ce484222325;
            for s in v.iter() {
                for b in s.bytes().chain(std::iter::once(b',')) {
                    h ^= b as u64;
                    h = h.wrapping_mul(0x100000001b3);
                }
            }
            let n = v.len();
            v.clear();
            (n, format!("{h:016x}"))
        }
    }

    fn data() -> Value {
        serde_json::from_str(include_str!("../tests/data/prque.json")).unwrap()
    }

    #[test]
    fn go_differential_prque_scripts() {
        let all = data();
        let scripts = all["prque"].as_array().unwrap();
        assert!(scripts.len() >= 80);
        let mut big_seen = 0;
        for (n, sc) in scripts.iter().enumerate() {
            let wrap = sc["wrap"].as_bool().unwrap();
            let use_cb = sc["cb"].as_bool().unwrap();
            let big = sc["big"].as_bool().unwrap();
            let log = CallLog::new();
            let cb: Option<SetIndexCallback<i64>> = if use_cb {
                let l = log.0.clone();
                Some(Box::new(move |v, i| l.lock().unwrap().push(format!("{v}:{i}"))))
            } else {
                None
            };
            let mut q: Prque<i64> = if wrap { Prque::new_wrap_around(cb) } else { Prque::new(cb) };
            let ops = sc["ops"].as_array().unwrap();
            let results = sc["results"].as_array().unwrap();
            let mut acc: Vec<String> = vec![];
            for (i, (op, want)) in ops.iter().zip(results).enumerate() {
                let mut got = serde_json::Map::new();
                match op["op"].as_str().unwrap() {
                    "push" => q.push(op["v"].as_i64().unwrap(), op["p"].as_i64().unwrap()),
                    "pop" => {
                        let (v, p) = q.pop();
                        got.insert("v".into(), v.into());
                        got.insert("p".into(), p.into());
                    }
                    "pop_item" => {
                        got.insert("v".into(), q.pop_item().into());
                    }
                    "peek" => {
                        let (v, p) = q.peek();
                        got.insert("v".into(), (*v).into());
                        got.insert("p".into(), p.into());
                    }
                    "remove" => {
                        q.remove(op["i"].as_i64().unwrap() as isize);
                    }
                    "reset" => q.reset(),
                    "size" => {
                        got.insert("size".into(), q.len().into());
                        got.insert("empty".into(), q.is_empty().into());
                    }
                    o => panic!("op {o}"),
                }
                if big {
                    acc.append(&mut log.0.lock().unwrap());
                } else {
                    let (c, h) = log.take();
                    got.insert("ncalls".into(), c.into());
                    got.insert("calls".into(), h.into());
                }
                assert_eq!(Value::Object(got), *want, "prque script {n} op {i} {op}");
            }
            if big {
                big_seen += 1;
                *log.0.lock().unwrap() = acc;
                let (c, h) = log.take();
                assert_eq!(sc["final"]["ncalls"].as_u64().unwrap() as usize, c, "script {n} total setIndex calls");
                assert_eq!(sc["final"]["calls"].as_str().unwrap(), h, "script {n} setIndex call sequence");
            }
        }
        assert_eq!(big_seen, 3);
    }

    struct LItem {
        p: i64,
        maxp: i64,
        last: AbsTime,
        index: isize,
    }

    #[test]
    fn go_differential_lazy_scripts() {
        let all = data();
        let scripts = all["lazy"].as_array().unwrap();
        assert!(scripts.len() >= 40);
        for (n, sc) in scripts.iter().enumerate() {
            let period = Duration(sc["period"].as_i64().unwrap());
            let ops = sc["ops"].as_array().unwrap();
            let results = sc["results"].as_array().unwrap();
            let clock = Simulated::new();
            let log = CallLog::new();
            // initial priorities are drawn from Go's rng, so recover them from the first
            // "push"/"bump" semantics: they are part of the script data
            let items: Arc<Mutex<Vec<LItem>>> = Arc::new(Mutex::new(
                sc["items"].as_array().unwrap().iter().map(|p| LItem { p: p.as_i64().unwrap(), maxp: 0, last: AbsTime(0), index: -1 }).collect(),
            ));
            let (i1, i2, i3) = (items.clone(), items.clone(), items.clone());
            let l = log.0.clone();
            let q = LazyQueue::<usize>::new(
                Box::new(move |a, i| {
                    i1.lock().unwrap()[*a].index = i;
                    l.lock().unwrap().push(format!("{a}:{i}"));
                }),
                Box::new(move |a| i2.lock().unwrap()[*a].p),
                Box::new(move |a, until| {
                    let mut g = i3.lock().unwrap();
                    let it = &mut g[*a];
                    it.maxp = it.p + (until.0 - it.last.0) / 1000;
                    it.maxp
                }),
                Arc::new(clock.clone()),
                period,
            );
            let q = Arc::new(Mutex::new(q));
            let mut qq = q.lock().unwrap();
            // Go's NewLazyQueue refreshes while constructing; discard those callbacks
            // (the Go script log starts after construction as well)
            log.0.lock().unwrap().clear();
            for (i, (op, want)) in ops.iter().zip(results).enumerate() {
                let mut got = serde_json::Map::new();
                let id = op["id"].as_u64().unwrap_or(0) as usize;
                match op["op"].as_str().unwrap() {
                    "push" => qq.push(id),
                    "bump" => {
                        let (p, maxp, idx) = {
                            let mut g = items.lock().unwrap();
                            g[id].p += op["delta"].as_i64().unwrap();
                            g[id].last = clock.now();
                            (g[id].p, g[id].maxp, g[id].index)
                        };
                        if p > maxp {
                            qq.update(idx);
                            got.insert("updated".into(), true.into());
                        }
                    }
                    "pop" => {
                        let (d, p) = qq.pop().unwrap();
                        got.insert("id".into(), d.into());
                        got.insert("p".into(), p.into());
                        if op["push_back"].as_bool().unwrap_or(false) {
                            qq.push(d);
                        }
                    }
                    "pop_item" => {
                        got.insert("id".into(), qq.pop_item().unwrap().into());
                    }
                    "multi_pop" => {
                        let lim = op["limit"].as_u64().unwrap() as usize;
                        let push_back = op["push_back"].as_bool().unwrap();
                        let mut seen: Vec<[i64; 2]> = vec![];
                        qq.multi_pop(|q, data, pri| {
                            seen.push([data as i64, pri]);
                            if push_back {
                                q.push(data);
                            }
                            seen.len() < lim
                        });
                        got.insert("got".into(), serde_json::to_value(&seen).unwrap());
                    }
                    "remove" => {
                        let idx = items.lock().unwrap()[id].index;
                        got.insert("id".into(), qq.remove(idx).unwrap().into());
                    }
                    "run_refresh" => {
                        clock.run(Duration(op["d"].as_i64().unwrap()));
                        qq.refresh_if_due();
                    }
                    "size" => {
                        got.insert("size".into(), qq.len().into());
                        got.insert("empty".into(), qq.is_empty().into());
                    }
                    o => panic!("op {o}"),
                }
                let (c, h) = log.take();
                got.insert("ncalls".into(), c.into());
                got.insert("calls".into(), h.into());
                assert_eq!(Value::Object(got), *want, "lazy script {n} op {i} {op}");
            }
        }
    }
}
