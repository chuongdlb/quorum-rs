//! Rust replacement for Go's `time.AfterFunc` / `*time.Timer` as the QBFT core uses them.
//!
//! Go runs timers on the runtime timer heap, not on a goroutine per timer. The shared
//! `mclock` wheel does the same here: scheduling and stopping cost no thread, only a firing
//! timer runs its callback (on a fresh thread, as Go does).
//!
//! Like Go's `Timer.Stop`, `stop` never waits for a callback that already started, returns
//! whether it prevented the call, and a duration of zero or less fires immediately. A stopped
//! timer never runs its callback. Dropping a `Timer` does not stop it (a Go timer whose
//! reference is overwritten keeps running too).

use std::sync::atomic::{AtomicU64, Ordering};

use quorum_common::mclock::{Clock, System};

/// A cancellable one-shot timer (Go `*time.Timer` created by `time.AfterFunc`).
pub(crate) struct Timer {
    id: u64,
    inner: Box<dyn quorum_common::mclock::Timer>,
}

static NEXT_TIMER_ID: AtomicU64 = AtomicU64::new(1);

impl Timer {
    /// A fresh timer identity, for callbacks that need to know their own timer.
    pub(crate) fn next_id() -> u64 {
        NEXT_TIMER_ID.fetch_add(1, Ordering::Relaxed)
    }

    /// Go `time.AfterFunc(d, f)`.
    pub(crate) fn after_func<F: FnOnce() + Send + 'static>(d: std::time::Duration, f: F) -> Timer {
        Self::after_func_with_id(Self::next_id(), d, f)
    }

    /// `after_func` with an identity obtained from [`Timer::next_id`].
    pub(crate) fn after_func_with_id<F: FnOnce() + Send + 'static>(id: u64, d: std::time::Duration, f: F) -> Timer {
        let nanos = i64::try_from(d.as_nanos()).unwrap_or(i64::MAX);
        let inner = System.after_func(quorum_common::duration::Duration(nanos), Box::new(f));
        Timer { id, inner }
    }

    /// Go `Timer.Stop`: true if the call stopped the timer, false if it had already fired or
    /// been stopped.
    pub(crate) fn stop(&self) -> bool {
        self.inner.stop()
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }
}

impl std::fmt::Debug for Timer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Timer{{id: {}}}", self.id)
    }
}

/// Go's `time.Duration` (int64 nanoseconds) as a `std::time::Duration` for `AfterFunc`: zero
/// or negative durations fire immediately.
pub(crate) fn go_duration(ns: i64) -> std::time::Duration {
    if ns <= 0 {
        std::time::Duration::ZERO
    } else {
        std::time::Duration::from_nanos(ns as u64)
    }
}
