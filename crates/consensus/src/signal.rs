//! A closable broadcast signal: the Go `chan struct{}` that is only ever closed (`quit`,
//! `stop`, `abort`). Cloning shares the signal; `close` is idempotent. [`Signal::subscribe`]
//! stands in for putting the channel in a `select`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Default)]
struct State {
    closed: bool,
    listeners: Vec<Box<dyn FnOnce() + Send>>,
}

#[derive(Clone, Default)]
pub struct Signal(Arc<(Mutex<State>, Condvar, AtomicBool)>);

impl std::fmt::Debug for Signal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Signal(closed={})", self.is_closed())
    }
}

impl Signal {
    pub fn new() -> Signal {
        Signal::default()
    }

    /// `close(ch)`; closing twice is allowed (Go would panic, callers guard against it).
    pub fn close(&self) {
        let (m, c, flag) = &*self.0;
        let listeners = {
            let mut g = m.lock().unwrap();
            if g.closed {
                return;
            }
            g.closed = true;
            flag.store(true, Ordering::SeqCst);
            std::mem::take(&mut g.listeners)
        };
        c.notify_all();
        for l in listeners {
            l();
        }
    }

    /// Whether the signal is closed (`select { case <-ch: ... default: }`).
    pub fn is_closed(&self) -> bool {
        self.0 .2.load(Ordering::SeqCst)
    }

    /// Blocks until the signal is closed.
    pub fn wait(&self) {
        let (m, c, _) = &*self.0;
        let mut g = m.lock().unwrap();
        while !g.closed {
            g = c.wait(g).unwrap();
        }
    }

    /// Blocks until the signal is closed or the timeout elapses; true if closed.
    pub fn wait_timeout(&self, d: Duration) -> bool {
        let (m, c, _) = &*self.0;
        let g = m.lock().unwrap();
        let (g, _) = c.wait_timeout_while(g, d, |s| !s.closed).unwrap();
        g.closed
    }

    /// Runs `f` once when the signal closes (immediately, if it already is closed). Used to
    /// turn a closed channel into an event of a `select`-like receive loop.
    pub fn subscribe(&self, f: impl FnOnce() + Send + 'static) {
        let (m, _, _) = &*self.0;
        let mut g = m.lock().unwrap();
        if g.closed {
            drop(g);
            f();
        } else {
            g.listeners.push(Box::new(f));
        }
    }
}
