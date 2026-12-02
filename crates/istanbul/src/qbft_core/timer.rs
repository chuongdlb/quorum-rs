//! Rust replacement for Go's `time.AfterFunc` / `*time.Timer` as the QBFT core uses them.
//!
//! `after_func` runs `f` on its own thread once `d` has elapsed, unless `stop` is called first.
//! Like Go's `Timer.Stop`, `stop` never waits for a callback that already started, returns
//! whether it prevented the call, and a duration of zero or less fires immediately. A stopped
//! timer never runs its callback: the waiting thread re-checks the state under the same lock
//! `stop` takes before it commits to firing. Dropping a `Timer` does not stop it (a Go timer
//! whose reference is overwritten keeps running too).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TimerState {
    Pending,
    Stopped,
    Fired,
}

struct Shared {
    state: Mutex<TimerState>,
    cv: Condvar,
}

/// A cancellable one-shot timer (Go `*time.Timer` created by `time.AfterFunc`).
pub(crate) struct Timer {
    id: u64,
    shared: Arc<Shared>,
}

static NEXT_TIMER_ID: AtomicU64 = AtomicU64::new(1);

impl Timer {
    /// A fresh timer identity, for callbacks that need to know their own timer.
    pub(crate) fn next_id() -> u64 {
        NEXT_TIMER_ID.fetch_add(1, Ordering::Relaxed)
    }

    /// Go `time.AfterFunc(d, f)`.
    pub(crate) fn after_func<F: FnOnce() + Send + 'static>(d: Duration, f: F) -> Timer {
        Self::after_func_with_id(Self::next_id(), d, f)
    }

    /// `after_func` with an identity obtained from [`Timer::next_id`].
    pub(crate) fn after_func_with_id<F: FnOnce() + Send + 'static>(id: u64, d: Duration, f: F) -> Timer {
        let shared = Arc::new(Shared { state: Mutex::new(TimerState::Pending), cv: Condvar::new() });
        let s = shared.clone();
        let deadline = Instant::now().checked_add(d);
        std::thread::Builder::new()
            .name("qbft-timer".into())
            .spawn(move || {
                let mut st = s.state.lock().unwrap();
                loop {
                    if *st != TimerState::Pending {
                        return;
                    }
                    let now = Instant::now();
                    let wait = match deadline {
                        Some(dl) if dl > now => dl - now,
                        Some(_) => break,
                        // a deadline beyond `Instant`'s range: wait in large steps
                        None => Duration::from_secs(3600),
                    };
                    st = s.cv.wait_timeout(st, wait).unwrap().0;
                }
                *st = TimerState::Fired;
                drop(st);
                f();
            })
            .expect("spawning the qbft timer thread");
        Timer { id, shared }
    }

    /// Go `Timer.Stop`: true if the call stopped the timer, false if it had already fired or
    /// been stopped.
    pub(crate) fn stop(&self) -> bool {
        let mut st = self.shared.state.lock().unwrap();
        if *st == TimerState::Pending {
            *st = TimerState::Stopped;
            self.shared.cv.notify_all();
            true
        } else {
            false
        }
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }
}

impl std::fmt::Debug for Timer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Timer{{id: {}, state: {:?}}}", self.id, *self.shared.state.lock().unwrap())
    }
}

/// Go's `time.Duration` (int64 nanoseconds) as a `std::time::Duration` for `AfterFunc`: zero
/// or negative durations fire immediately.
pub(crate) fn go_duration(ns: i64) -> Duration {
    if ns <= 0 {
        Duration::ZERO
    } else {
        Duration::from_nanos(ns as u64)
    }
}
