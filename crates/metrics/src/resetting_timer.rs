//! Port of `metrics/resetting_timer.go`.

use crate::enabled;
use crate::registry::{with_registry, Metric, Registry};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Go `InitialResettingTimerSliceCap`.
pub const INITIAL_RESETTING_TIMER_SLICE_CAP: usize = 10;

/// Go `ResettingTimer`: records durations and reports them once per snapshot, then resets.
pub trait ResettingTimer: Send + Sync {
    fn values(&self) -> Vec<i64>;
    fn snapshot(&self) -> Arc<dyn ResettingTimer>;
    /// Panics on everything but a snapshot, like Go.
    fn percentiles(&self, ps: &[f64]) -> Vec<i64>;
    fn mean(&self) -> f64;
    fn time(&self, f: &mut dyn FnMut());
    fn update(&self, d: Duration);
    fn update_since(&self, t: Instant);
}

/// Go `NilResettingTimer`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NilResettingTimer;

impl ResettingTimer for NilResettingTimer {
    fn values(&self) -> Vec<i64> {
        Vec::new()
    }
    fn snapshot(&self) -> Arc<dyn ResettingTimer> {
        Arc::new(ResettingTimerSnapshot::new(Vec::new()))
    }
    fn percentiles(&self, _ps: &[f64]) -> Vec<i64> {
        panic!("Percentiles called on a NilResettingTimer");
    }
    fn mean(&self) -> f64 {
        panic!("Mean called on a NilResettingTimer");
    }
    fn time(&self, _f: &mut dyn FnMut()) {}
    fn update(&self, _d: Duration) {}
    fn update_since(&self, _t: Instant) {}
}

/// Go `StandardResettingTimer`.
pub struct StandardResettingTimer {
    values: Mutex<Vec<i64>>,
}

impl ResettingTimer for StandardResettingTimer {
    fn values(&self) -> Vec<i64> {
        self.values.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn snapshot(&self) -> Arc<dyn ResettingTimer> {
        let mut v = self.values.lock().unwrap_or_else(|e| e.into_inner());
        let current = std::mem::replace(&mut *v, Vec::with_capacity(INITIAL_RESETTING_TIMER_SLICE_CAP));
        Arc::new(ResettingTimerSnapshot::new(current))
    }
    fn percentiles(&self, _ps: &[f64]) -> Vec<i64> {
        panic!("Percentiles called on a StandardResettingTimer");
    }
    fn mean(&self) -> f64 {
        panic!("Mean called on a StandardResettingTimer");
    }
    fn time(&self, f: &mut dyn FnMut()) {
        let ts = Instant::now();
        f();
        self.update(ts.elapsed());
    }
    fn update(&self, d: Duration) {
        self.values.lock().unwrap_or_else(|e| e.into_inner()).push(d.as_nanos() as i64);
    }
    fn update_since(&self, ts: Instant) {
        self.values.lock().unwrap_or_else(|e| e.into_inner()).push(ts.elapsed().as_nanos() as i64);
    }
}

struct SnapState {
    values: Vec<i64>,
    mean: f64,
    threshold_boundaries: Vec<i64>,
    calculated: bool,
}

/// Go `ResettingTimerSnapshot`. Computing percentiles sorts the values in place, so
/// `values()` is sorted afterwards (the Prometheus and InfluxDB reporters rely on that).
pub struct ResettingTimerSnapshot {
    state: Mutex<SnapState>,
}

impl ResettingTimerSnapshot {
    pub fn new(values: Vec<i64>) -> ResettingTimerSnapshot {
        ResettingTimerSnapshot { state: Mutex::new(SnapState { values, mean: 0.0, threshold_boundaries: Vec::new(), calculated: false }) }
    }
}

fn calc(t: &mut SnapState, percentiles: &[f64]) {
    t.values.sort();
    let count = t.values.len();
    if count > 0 {
        let max = t.values[count - 1];
        let mut cumulative = vec![0i64; count];
        cumulative[0] = t.values[0];
        for i in 1..count {
            cumulative[i] = t.values[i].wrapping_add(cumulative[i - 1]);
        }
        t.threshold_boundaries = vec![0; percentiles.len()];
        let mut threshold_boundary = max;
        for (i, pct) in percentiles.iter().enumerate() {
            if count > 1 {
                let abs = if *pct >= 0.0 { *pct } else { 100.0 + pct };
                let mut index_of_perc = ((abs / 100.0) * count as f64 + 0.5).floor() as i64;
                if *pct >= 0.0 && index_of_perc > 0 {
                    index_of_perc -= 1; // index offset=0
                }
                // Go indexes the slice directly; out of range panics.
                threshold_boundary = t.values[index_of_perc as usize];
            }
            t.threshold_boundaries[i] = threshold_boundary;
        }
        let sum = cumulative[count - 1];
        t.mean = sum as f64 / count as f64;
    } else {
        t.threshold_boundaries = vec![0; percentiles.len()];
        t.mean = 0.0;
    }
    t.calculated = true;
}

impl ResettingTimer for ResettingTimerSnapshot {
    fn values(&self) -> Vec<i64> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).values.clone()
    }
    fn snapshot(&self) -> Arc<dyn ResettingTimer> {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Arc::new(ResettingTimerSnapshot { state: Mutex::new(SnapState { values: s.values.clone(), mean: s.mean, threshold_boundaries: s.threshold_boundaries.clone(), calculated: s.calculated }) })
    }
    fn percentiles(&self, percentiles: &[f64]) -> Vec<i64> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        calc(&mut s, percentiles);
        s.threshold_boundaries.clone()
    }
    fn mean(&self) -> f64 {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !s.calculated {
            calc(&mut s, &[]);
        }
        s.mean
    }
    fn time(&self, _f: &mut dyn FnMut()) {
        panic!("Time called on a ResettingTimerSnapshot");
    }
    fn update(&self, _d: Duration) {
        panic!("Update called on a ResettingTimerSnapshot");
    }
    fn update_since(&self, _t: Instant) {
        panic!("UpdateSince called on a ResettingTimerSnapshot");
    }
}

/// Go `NewResettingTimer`.
pub fn new_resetting_timer() -> Arc<dyn ResettingTimer> {
    if !enabled() {
        return Arc::new(NilResettingTimer);
    }
    Arc::new(StandardResettingTimer { values: Mutex::new(Vec::with_capacity(INITIAL_RESETTING_TIMER_SLICE_CAP)) })
}

/// Go `GetOrRegisterResettingTimer`.
pub fn get_or_register_resetting_timer(name: &str, r: Option<&dyn Registry>) -> Arc<dyn ResettingTimer> {
    with_registry(r, |r| match r.get_or_register(name, &|| Metric::ResettingTimer(new_resetting_timer())) {
        Metric::ResettingTimer(t) => t,
        other => panic!("interface conversion: {} is not metrics.ResettingTimer", other.type_name()),
    })
}

/// Go `NewRegisteredResettingTimer`.
pub fn new_registered_resetting_timer(name: &str, r: Option<&dyn Registry>) -> Arc<dyn ResettingTimer> {
    let t = new_resetting_timer();
    with_registry(r, |r| {
        let _ = r.register(name, Metric::ResettingTimer(t.clone()));
    });
    t
}
