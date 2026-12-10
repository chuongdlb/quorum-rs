//! The part of go-ethereum `event` the accounts packages use: a `Feed` that broadcasts to
//! subscribed channels and the `Subscription` handle of one subscriber.

use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};

/// Go `event.Subscription`.
pub trait Subscription: Send + Sync {
    /// Cancels the subscription and releases its resources. Safe to call more than once.
    fn unsubscribe(&self);
}

struct Slot<T> {
    id: u64,
    sink: SyncSender<T>,
}

struct FeedInner<T> {
    next: u64,
    slots: Vec<Slot<T>>,
}

/// Go `event.Feed`: delivers each sent value to all subscribed channels. Like Go's feed,
/// `send` blocks until every subscriber has accepted the value.
pub struct Feed<T: Clone + Send + 'static> {
    inner: Arc<Mutex<FeedInner<T>>>,
}

impl<T: Clone + Send + 'static> Default for Feed<T> {
    fn default() -> Self {
        Feed { inner: Arc::new(Mutex::new(FeedInner { next: 0, slots: Vec::new() })) }
    }
}

impl<T: Clone + Send + 'static> Feed<T> {
    pub fn new() -> Feed<T> {
        Feed::default()
    }

    /// Go `Feed.Subscribe`.
    pub fn subscribe(&self, sink: SyncSender<T>) -> Arc<dyn Subscription> {
        let mut g = self.inner.lock().unwrap();
        let id = g.next;
        g.next += 1;
        g.slots.push(Slot { id, sink });
        Arc::new(FeedSubscription { feed: self.inner.clone(), id })
    }

    /// Number of live subscriptions (Go `SubscriptionScope.Count` for a scope tracking one feed).
    pub fn subscriber_count(&self) -> usize {
        self.inner.lock().unwrap().slots.len()
    }

    /// Go `Feed.Send`: returns the number of subscribers that received the value. A
    /// subscriber whose receiver is gone is dropped.
    pub fn send(&self, value: T) -> usize {
        let sinks: Vec<(u64, SyncSender<T>)> = self.inner.lock().unwrap().slots.iter().map(|s| (s.id, s.sink.clone())).collect();
        let mut n = 0;
        let mut dead = Vec::new();
        for (id, sink) in sinks {
            match sink.send(value.clone()) {
                Ok(()) => n += 1,
                Err(_) => dead.push(id),
            }
        }
        if !dead.is_empty() {
            self.inner.lock().unwrap().slots.retain(|s| !dead.contains(&s.id));
        }
        n
    }
}

struct FeedSubscription<T: Clone + Send + 'static> {
    feed: Arc<Mutex<FeedInner<T>>>,
    id: u64,
}

impl<T: Clone + Send + 'static> Subscription for FeedSubscription<T> {
    fn unsubscribe(&self) {
        self.feed.lock().unwrap().slots.retain(|s| s.id != self.id);
    }
}

/// Go `event.NewSubscription`-style handle that runs a closure once on unsubscribe.
pub struct FuncSubscription {
    f: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl FuncSubscription {
    pub fn new(f: impl FnOnce() + Send + 'static) -> Arc<dyn Subscription> {
        Arc::new(FuncSubscription { f: Mutex::new(Some(Box::new(f))) })
    }
}

impl Subscription for FuncSubscription {
    fn unsubscribe(&self) {
        if let Some(f) = self.f.lock().unwrap().take() {
            f();
        }
    }
}
