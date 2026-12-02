//! The one-minute rate of Go's `metrics.NewMeterForced()` (`Mark`, `Rate1`): an
//! exponentially weighted moving average ticked every five seconds. Go ticks from a global
//! arbiter thread; here the elapsed ticks are applied lazily when the meter is read or marked.

use std::sync::Mutex;
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_secs(5);

struct State {
    uncounted: i64,
    rate: f64, // per nanosecond
    init: bool,
    last_tick: Instant,
}

pub struct Meter(Mutex<State>);

impl Meter {
    pub fn new() -> Meter {
        Meter(Mutex::new(State { uncounted: 0, rate: 0.0, init: false, last_tick: Instant::now() }))
    }

    fn catch_up(s: &mut State) {
        let alpha = 1.0 - (-5.0f64 / 60.0).exp();
        while s.last_tick.elapsed() >= TICK {
            s.last_tick += TICK;
            let instant = s.uncounted as f64 / TICK.as_nanos() as f64;
            s.uncounted = 0;
            if s.init {
                s.rate += alpha * (instant - s.rate);
            } else {
                s.init = true;
                s.rate = instant;
            }
        }
    }

    /// `Mark(n)`
    pub fn mark(&self, n: i64) {
        let mut s = self.0.lock().unwrap();
        Meter::catch_up(&mut s);
        s.uncounted += n;
    }

    /// `Rate1()`: events per second over the last minute.
    pub fn rate1(&self) -> f64 {
        let mut s = self.0.lock().unwrap();
        Meter::catch_up(&mut s);
        s.rate * 1e9
    }
}
