//! `event.Feed`: one-to-many event delivery. Subscribers receive on an unbounded channel, so
//! `send` never blocks (Go blocks until every subscriber has taken the value; the order seen by
//! each subscriber is the same).

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

struct Sub<T> {
    id: u64,
    tx: Sender<T>,
}

struct Inner<T> {
    next: u64,
    subs: Vec<Sub<T>>,
}

/// A feed of `T` events.
pub struct Feed<T: Clone + Send + 'static> {
    inner: Arc<Mutex<Inner<T>>>,
}

impl<T: Clone + Send + 'static> Default for Feed<T> {
    fn default() -> Self {
        Feed { inner: Arc::new(Mutex::new(Inner { next: 0, subs: Vec::new() })) }
    }
}

/// `event.Subscription`
pub struct Subscription<T: Clone + Send + 'static> {
    id: u64,
    feed: Arc<Mutex<Inner<T>>>,
}

impl<T: Clone + Send + 'static> Feed<T> {
    pub fn new() -> Feed<T> {
        Feed::default()
    }

    /// `Subscribe`
    pub fn subscribe(&self) -> (Receiver<T>, Subscription<T>) {
        let (tx, rx) = channel();
        let mut g = self.inner.lock().unwrap();
        let id = g.next;
        g.next += 1;
        g.subs.push(Sub { id, tx });
        (rx, Subscription { id, feed: self.inner.clone() })
    }

    /// `Send`: returns the number of subscribers the value was delivered to.
    pub fn send(&self, v: T) -> usize {
        let mut g = self.inner.lock().unwrap();
        let mut n = 0;
        // a subscriber whose receiver is gone is dropped (Go requires an Unsubscribe)
        g.subs.retain(|s| {
            let ok = s.tx.send(v.clone()).is_ok();
            if ok {
                n += 1;
            }
            ok
        });
        n
    }

    pub fn subscriber_count(&self) -> usize {
        self.inner.lock().unwrap().subs.len()
    }
}

impl<T: Clone + Send + 'static> Subscription<T> {
    /// A handle that unsubscribes without borrowing the subscription (used by `SubscriptionScope`).
    pub fn unsubscribe_fn(&self) -> Box<dyn Fn() + Send + Sync> {
        let (id, feed) = (self.id, self.feed.clone());
        Box::new(move || {
            let mut g = feed.lock().unwrap();
            g.subs.retain(|s| s.id != id);
        })
    }

    /// `Unsubscribe`
    pub fn unsubscribe(&self) {
        let mut g = self.feed.lock().unwrap();
        g.subs.retain(|s| s.id != self.id);
    }
}

impl<T: Clone + Send + 'static> Drop for Subscription<T> {
    fn drop(&mut self) {
        self.unsubscribe();
    }
}
