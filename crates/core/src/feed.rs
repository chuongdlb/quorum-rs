//! `event.Feed`: one-to-many event delivery. Subscribers receive on an unbounded channel, so
//! `send` never blocks (Go blocks until every subscriber has taken the value; the order seen by
//! each subscriber is the same).

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

enum Sink<T> {
    Channel(Sender<T>),
    Callback(Arc<dyn Fn(T) + Send + Sync>),
}

struct Sub<T> {
    id: u64,
    sink: Sink<T>,
}

struct Inner<T> {
    next: u64,
    subs: Vec<Sub<T>>,
}

/// A feed of `T` events.
pub struct Feed<T: Clone + Send + 'static> {
    inner: Arc<Mutex<Inner<T>>>,
    /// Serializes `send` so callback subscribers see events in send order even though the
    /// callbacks run without the inner lock held.
    send_lock: Mutex<()>,
}

impl<T: Clone + Send + 'static> Default for Feed<T> {
    fn default() -> Self {
        Feed { inner: Arc::new(Mutex::new(Inner { next: 0, subs: Vec::new() })), send_lock: Mutex::new(()) }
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
        g.subs.push(Sub { id, sink: Sink::Channel(tx) });
        (rx, Subscription { id, feed: self.inner.clone() })
    }

    /// A subscription whose callback runs in the sender's thread, before `send` returns. The
    /// callback is invoked without the feed lock held, so it may subscribe or unsubscribe.
    pub fn subscribe_fn(&self, f: impl Fn(T) + Send + Sync + 'static) -> Subscription<T> {
        let mut g = self.inner.lock().unwrap();
        let id = g.next;
        g.next += 1;
        g.subs.push(Sub { id, sink: Sink::Callback(Arc::new(f)) });
        Subscription { id, feed: self.inner.clone() }
    }

    /// `Send`: returns the number of subscribers the value was delivered to.
    pub fn send(&self, v: T) -> usize {
        let _send = self.send_lock.lock().unwrap();
        let mut callbacks: Vec<Arc<dyn Fn(T) + Send + Sync>> = Vec::new();
        let mut n = 0;
        {
            let mut g = self.inner.lock().unwrap();
            // a subscriber whose receiver is gone is dropped (Go requires an Unsubscribe)
            g.subs.retain(|s| match &s.sink {
                Sink::Channel(tx) => {
                    let ok = tx.send(v.clone()).is_ok();
                    if ok {
                        n += 1;
                    }
                    ok
                }
                Sink::Callback(f) => {
                    callbacks.push(f.clone());
                    n += 1;
                    true
                }
            });
        }
        for f in callbacks {
            f(v.clone());
        }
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


#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A callback subscriber runs in `send`'s thread before `send` returns, and unsubscribing
    /// stops it; it may also subscribe from inside the callback (the feed lock is not held).
    #[test]
    fn callback_subscriber_is_synchronous() {
        let feed: Feed<u64> = Feed::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let sub = feed.subscribe_fn(move |v| s.lock().unwrap().push(v));
        assert_eq!(feed.send(1), 1);
        // no waiting: the callback has already run
        assert_eq!(*seen.lock().unwrap(), vec![1]);
        assert_eq!(feed.send(2), 1);
        assert_eq!(*seen.lock().unwrap(), vec![1, 2]);
        sub.unsubscribe();
        assert_eq!(feed.send(3), 0);
        assert_eq!(*seen.lock().unwrap(), vec![1, 2]);

        // subscribing from inside a callback must not deadlock on the feed lock
        let f: Arc<Feed<u64>> = Arc::new(Feed::new());
        let count = Arc::new(AtomicUsize::new(0));
        let kept: Arc<Mutex<Option<Subscription<u64>>>> = Arc::new(Mutex::new(None));
        let (f2, c2, k2) = (f.clone(), count.clone(), kept.clone());
        let _outer = f.subscribe_fn(move |v| {
            if v == 1 {
                let c3 = c2.clone();
                let sub = f2.subscribe_fn(move |_| {
                    c3.fetch_add(1, Ordering::SeqCst);
                });
                *k2.lock().unwrap() = Some(sub);
            }
        });
        assert_eq!(f.send(1), 1);
        assert_eq!(f.send(2), 2);
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}
