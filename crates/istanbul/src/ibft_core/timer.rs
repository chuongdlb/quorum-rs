//! The part of Go's `time.Timer` the core uses: `time.AfterFunc(d, f)` and `Timer.Stop`.
//!
//! Go runs timers on the runtime timer heap, not on a goroutine per timer. The shared
//! `mclock` wheel does the same here (one lazily started thread for every timer, callbacks run
//! on a fresh thread only when the timer actually fires).

use quorum_common::mclock::{Clock, System};

/// Go `*time.Timer` created by `time.AfterFunc`.
pub(crate) struct Timer {
    inner: Box<dyn quorum_common::mclock::Timer>,
}

impl Timer {
    /// Go `time.AfterFunc`: runs `f` after `d` unless the timer is stopped first.
    pub(crate) fn after_func<F: FnOnce() + Send + 'static>(d: std::time::Duration, f: F) -> Timer {
        let nanos = i64::try_from(d.as_nanos()).unwrap_or(i64::MAX);
        let inner = System.after_func(quorum_common::duration::Duration(nanos), Box::new(f));
        Timer { inner }
    }

    /// Go `Timer.Stop`: prevents the timer from firing; returns false if it already fired or
    /// was stopped.
    pub(crate) fn stop(&self) -> bool {
        self.inner.stop()
    }
}
