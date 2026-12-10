//! The part of Go's `time.Timer` the core uses: `time.AfterFunc(d, f)` and `Timer.Stop`.
//!
//! Go runs `f` in its own goroutine when the timer fires; here a thread waits for the deadline
//! (or for `stop`, which wakes it at once) and then runs `f`. The core's callbacks only post an
//! event to the backend's `EventMux`, as in Go.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Go `*time.Timer` created by `time.AfterFunc`.
pub(crate) struct Timer {
    /// `true` once the timer was stopped or has fired.
    done: Arc<(Mutex<bool>, Condvar)>,
}

impl Timer {
    /// Go `time.AfterFunc`: runs `f` after `d` unless the timer is stopped first.
    pub(crate) fn after_func<F: FnOnce() + Send + 'static>(d: Duration, f: F) -> Timer {
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let state = done.clone();
        let spawned = std::thread::Builder::new().name("ibft-timer".into()).spawn(move || {
            // A duration that overflows `Instant` never fires (Go's maximum duration is ~292
            // years).
            let deadline = Instant::now().checked_add(d);
            let (lock, cv) = &*state;
            let mut finished = lock.lock().unwrap();
            loop {
                if *finished {
                    return;
                }
                match deadline {
                    Some(deadline) => {
                        let now = Instant::now();
                        if now >= deadline {
                            break;
                        }
                        finished = cv.wait_timeout(finished, deadline - now).unwrap().0;
                    }
                    None => finished = cv.wait(finished).unwrap(),
                }
            }
            *finished = true;
            drop(finished);
            f();
        });
        if let Err(e) = spawned {
            // Go's runtime timers cannot fail to start; a thread that cannot be spawned leaves the
            // timer without effect, which is reported.
            log::error!("Failed to start timer thread err={e}");
        }
        Timer { done }
    }

    /// Go `Timer.Stop`: prevents the timer from firing; returns false if it already fired or
    /// was stopped.
    pub(crate) fn stop(&self) -> bool {
        let (lock, cv) = &*self.done;
        let mut finished = lock.lock().unwrap();
        let was_active = !*finished;
        *finished = true;
        cv.notify_all();
        was_active
    }
}
