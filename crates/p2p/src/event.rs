//! A small multi-subscriber event feed (the subset of Go's `event.Feed` that p2p needs).
//!
//! Unlike Go's `Feed`, `send` never blocks: every subscriber has an unbounded queue, so a slow
//! subscriber cannot stall the sender (and `Server::remove_peer`, which waits for the drop event,
//! cannot deadlock).

use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

struct Inner<T> {
    next_id: u64,
    subs: Vec<(u64, mpsc::UnboundedSender<T>)>,
}

/// Go `event.Feed`.
pub struct Feed<T> {
    inner: Arc<Mutex<Inner<T>>>,
}

impl<T> Default for Feed<T> {
    fn default() -> Self {
        Feed { inner: Arc::new(Mutex::new(Inner { next_id: 0, subs: Vec::new() })) }
    }
}

impl<T> Clone for Feed<T> {
    fn clone(&self) -> Self {
        Feed { inner: self.inner.clone() }
    }
}

impl<T: Clone + Send + 'static> Feed<T> {
    pub fn new() -> Feed<T> {
        Feed::default()
    }

    /// Go `Subscribe`.
    pub fn subscribe(&self) -> Subscription<T> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut g = self.inner.lock().unwrap();
        let id = g.next_id;
        g.next_id += 1;
        g.subs.push((id, tx));
        Subscription { rx, id, feed: self.inner.clone() as Arc<Mutex<dyn Unsub>> }
    }

    /// Go `Send`: delivers `v` to all subscribers; returns the number of receivers.
    pub fn send(&self, v: T) -> usize {
        let g = self.inner.lock().unwrap();
        let mut n = 0;
        for (_, tx) in g.subs.iter() {
            if tx.send(v.clone()).is_ok() {
                n += 1;
            }
        }
        n
    }

    pub fn subscriber_count(&self) -> usize {
        self.inner.lock().unwrap().subs.len()
    }
}

trait Unsub: Send {
    fn unsub(&mut self, id: u64);
}

impl<T: Send> Unsub for Inner<T> {
    fn unsub(&mut self, id: u64) {
        self.subs.retain(|(i, _)| *i != id);
    }
}

/// Go `event.Subscription` together with its delivery channel.
pub struct Subscription<T> {
    rx: mpsc::UnboundedReceiver<T>,
    id: u64,
    feed: Arc<Mutex<dyn Unsub>>,
}

impl<T> Subscription<T> {
    /// Receives the next event; `None` once unsubscribed.
    pub async fn recv(&mut self) -> Option<T> {
        self.rx.recv().await
    }

    pub fn try_recv(&mut self) -> Option<T> {
        self.rx.try_recv().ok()
    }

    /// Go `Unsubscribe` (also done on drop).
    pub fn unsubscribe(self) {}
}

impl<T> Drop for Subscription<T> {
    fn drop(&mut self) {
        self.feed.lock().unwrap().unsub(self.id);
    }
}
