//! Port of `metrics/ewma.go`.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

/// Go `EWMA`: an exponentially-weighted moving average.
pub trait Ewma: Send + Sync {
    /// Rate in events per second.
    fn rate(&self) -> f64;
    fn snapshot(&self) -> Arc<dyn Ewma>;
    fn tick(&self);
    fn update(&self, n: i64);
}

/// Go `NewEWMA`.
pub fn new_ewma(alpha: f64) -> Arc<dyn Ewma> {
    Arc::new(StandardEwma::new(alpha))
}

// Go evaluates `1 - math.Exp(-5.0/60.0/N)` with the exponent as an exact constant that is
// then rounded once; dividing by the product keeps the single rounding.
pub fn new_ewma1() -> Arc<dyn Ewma> {
    new_ewma(1.0 - (-5.0f64 / 60.0).exp())
}

pub fn new_ewma5() -> Arc<dyn Ewma> {
    new_ewma(1.0 - (-5.0f64 / (60.0 * 5.0)).exp())
}

pub fn new_ewma15() -> Arc<dyn Ewma> {
    new_ewma(1.0 - (-5.0f64 / (60.0 * 15.0)).exp())
}

/// Go `NilEWMA`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NilEwma;

impl Ewma for NilEwma {
    fn rate(&self) -> f64 {
        0.0
    }
    fn snapshot(&self) -> Arc<dyn Ewma> {
        Arc::new(NilEwma)
    }
    fn tick(&self) {}
    fn update(&self, _n: i64) {}
}

/// Go `EWMASnapshot`.
#[derive(Clone, Copy, Debug)]
pub struct EwmaSnapshot(pub f64);

impl Ewma for EwmaSnapshot {
    fn rate(&self) -> f64 {
        self.0
    }
    fn snapshot(&self) -> Arc<dyn Ewma> {
        Arc::new(*self)
    }
    fn tick(&self) {
        panic!("Tick called on an EWMASnapshot");
    }
    fn update(&self, _n: i64) {
        panic!("Update called on an EWMASnapshot");
    }
}

/// Go `StandardEWMA`.
pub struct StandardEwma {
    uncounted: AtomicI64,
    alpha: f64,
    state: Mutex<(f64, bool)>, // rate, init
}

impl StandardEwma {
    pub fn new(alpha: f64) -> StandardEwma {
        StandardEwma { uncounted: AtomicI64::new(0), alpha, state: Mutex::new((0.0, false)) }
    }
}

impl Ewma for StandardEwma {
    fn rate(&self) -> f64 {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.0 * 1e9 // float64(time.Second)
    }
    fn snapshot(&self) -> Arc<dyn Ewma> {
        Arc::new(EwmaSnapshot(self.rate()))
    }
    fn tick(&self) {
        let count = self.uncounted.swap(0, Ordering::SeqCst);
        let instant_rate = count as f64 / 5e9; // float64(5*time.Second)
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.1 {
            s.0 += self.alpha * (instant_rate - s.0);
        } else {
            s.1 = true;
            s.0 = instant_rate;
        }
    }
    fn update(&self, n: i64) {
        self.uncounted.fetch_add(n, Ordering::SeqCst);
    }
}
