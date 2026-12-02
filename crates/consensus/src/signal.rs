//! A closable broadcast signal: the Go `chan struct{}` that is only ever closed (`quit`,
//! `stop`, `abort`). Cloning shares the signal; `close` is idempotent.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Clone, Default)]
pub struct Signal(Arc<(Mutex<bool>, Condvar)>);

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
        let (m, c) = &*self.0;
        *m.lock().unwrap() = true;
        c.notify_all();
    }

    /// Whether the signal is closed (`select { case <-ch: ... default: }`).
    pub fn is_closed(&self) -> bool {
        *self.0 .0.lock().unwrap()
    }

    /// Blocks until the signal is closed.
    pub fn wait(&self) {
        let (m, c) = &*self.0;
        let mut g = m.lock().unwrap();
        while !*g {
            g = c.wait(g).unwrap();
        }
    }

    /// Blocks until the signal is closed or the timeout elapses; true if closed.
    pub fn wait_timeout(&self, d: Duration) -> bool {
        let (m, c) = &*self.0;
        let g = m.lock().unwrap();
        let (g, _) = c.wait_timeout_while(g, d, |closed| !*closed).unwrap();
        *g
    }
}
