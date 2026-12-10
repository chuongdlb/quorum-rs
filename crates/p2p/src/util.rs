//! Port of `p2p/util.go` (`expHeap`) plus small async helpers shared by the package.

use quorum_common::mclock::AbsTime;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::future::Future;
use std::pin::Pin;
use tokio::sync::watch;

/// A boxed, sendable future (used where Go has function values and interfaces with blocking
/// methods).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Go `expHeap`: a priority queue of strings ordered by expiry time.
#[derive(Default, Debug)]
pub struct ExpHeap {
    h: BinaryHeap<Reverse<(AbsTime, String)>>,
}

impl ExpHeap {
    /// Go `nextExpiry`: the expiry time of the earliest item. Panics when empty (as Go does).
    pub fn next_expiry(&self) -> AbsTime {
        self.h.peek().expect("index out of range").0 .0
    }

    /// Go `add`.
    pub fn add(&mut self, item: &str, exp: AbsTime) {
        self.h.push(Reverse((exp, item.to_string())));
    }

    /// Go `contains`.
    pub fn contains(&self, item: &str) -> bool {
        self.h.iter().any(|Reverse((_, v))| v == item)
    }

    /// `add` for binary keys (Go strings may hold arbitrary bytes).
    pub fn add_bytes(&mut self, item: &[u8], exp: AbsTime) {
        self.h.push(Reverse((exp, byte_key(item))));
    }

    /// `contains` for binary keys.
    pub fn contains_bytes(&self, item: &[u8]) -> bool {
        let k = byte_key(item);
        self.h.iter().any(|Reverse((_, v))| *v == k)
    }

    /// Go `expire`: removes items with expiry time before `now`.
    pub fn expire(&mut self, now: AbsTime, mut on_exp: Option<&mut dyn FnMut(&str)>) {
        while let Some(Reverse((exp, _))) = self.h.peek() {
            if !(*exp < now) {
                break;
            }
            let Reverse((_, item)) = self.h.pop().unwrap();
            if let Some(f) = on_exp.as_mut() {
                f(&item);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.h.len()
    }

    pub fn is_empty(&self) -> bool {
        self.h.is_empty()
    }
}

/// Maps raw bytes to a `String` key one-to-one (each byte becomes the char of the same
/// value), so that Go's byte-string heap keys can be stored in a `String`.
fn byte_key(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

/// A one-shot, multi-waiter close signal (Go `chan struct{}` that is closed once).
#[derive(Clone)]
pub struct Signal {
    tx: std::sync::Arc<watch::Sender<bool>>,
}

impl Default for Signal {
    fn default() -> Self {
        Signal::new()
    }
}

impl Signal {
    pub fn new() -> Signal {
        Signal { tx: std::sync::Arc::new(watch::channel(false).0) }
    }

    /// Go `close(ch)`; idempotent.
    pub fn fire(&self) {
        self.tx.send_replace(true);
    }

    pub fn is_fired(&self) -> bool {
        *self.tx.borrow()
    }

    /// Resolves when the signal fires (immediately if it already has).
    pub async fn wait(&self) {
        let mut rx = self.tx.subscribe();
        let _ = rx.wait_for(|v| *v).await;
    }
}
