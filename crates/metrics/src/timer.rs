//! Port of `metrics/timer.go`.

use crate::enabled;
use crate::histogram::{new_histogram, Histogram};
use crate::meter::{new_meter, Meter};
use crate::registry::{with_registry, Metric, Registry};
use crate::sample::ExpDecaySample;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Go `Timer`: captures the duration and rate of events.
pub trait Timer: Send + Sync {
    fn count(&self) -> i64;
    fn max(&self) -> i64;
    fn mean(&self) -> f64;
    fn min(&self) -> i64;
    fn percentile(&self, p: f64) -> f64;
    fn percentiles(&self, ps: &[f64]) -> Vec<f64>;
    fn rate1(&self) -> f64;
    fn rate5(&self) -> f64;
    fn rate15(&self) -> f64;
    fn rate_mean(&self) -> f64;
    fn snapshot(&self) -> Arc<dyn Timer>;
    fn std_dev(&self) -> f64;
    fn stop(&self);
    fn sum(&self) -> i64;
    /// Go `Time(func())`.
    fn time(&self, f: &mut dyn FnMut());
    fn update(&self, d: Duration);
    fn update_since(&self, t: Instant);
    fn variance(&self) -> f64;
}

/// Go `NilTimer`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NilTimer;

impl Timer for NilTimer {
    fn count(&self) -> i64 {
        0
    }
    fn max(&self) -> i64 {
        0
    }
    fn mean(&self) -> f64 {
        0.0
    }
    fn min(&self) -> i64 {
        0
    }
    fn percentile(&self, _p: f64) -> f64 {
        0.0
    }
    fn percentiles(&self, ps: &[f64]) -> Vec<f64> {
        vec![0.0; ps.len()]
    }
    fn rate1(&self) -> f64 {
        0.0
    }
    fn rate5(&self) -> f64 {
        0.0
    }
    fn rate15(&self) -> f64 {
        0.0
    }
    fn rate_mean(&self) -> f64 {
        0.0
    }
    fn snapshot(&self) -> Arc<dyn Timer> {
        Arc::new(NilTimer)
    }
    fn std_dev(&self) -> f64 {
        0.0
    }
    fn stop(&self) {}
    fn sum(&self) -> i64 {
        0
    }
    fn time(&self, _f: &mut dyn FnMut()) {}
    fn update(&self, _d: Duration) {}
    fn update_since(&self, _t: Instant) {}
    fn variance(&self) -> f64 {
        0.0
    }
}

/// Go `StandardTimer`: a histogram of durations plus a meter.
pub struct StandardTimer {
    histogram: Arc<dyn Histogram>,
    meter: Arc<dyn Meter>,
    mutex: Mutex<()>,
}

impl Timer for StandardTimer {
    fn count(&self) -> i64 {
        self.histogram.count()
    }
    fn max(&self) -> i64 {
        self.histogram.max()
    }
    fn mean(&self) -> f64 {
        self.histogram.mean()
    }
    fn min(&self) -> i64 {
        self.histogram.min()
    }
    fn percentile(&self, p: f64) -> f64 {
        self.histogram.percentile(p)
    }
    fn percentiles(&self, ps: &[f64]) -> Vec<f64> {
        self.histogram.percentiles(ps)
    }
    fn rate1(&self) -> f64 {
        self.meter.rate1()
    }
    fn rate5(&self) -> f64 {
        self.meter.rate5()
    }
    fn rate15(&self) -> f64 {
        self.meter.rate15()
    }
    fn rate_mean(&self) -> f64 {
        self.meter.rate_mean()
    }
    fn snapshot(&self) -> Arc<dyn Timer> {
        let _g = self.mutex.lock().unwrap_or_else(|e| e.into_inner());
        Arc::new(TimerSnapshot { histogram: self.histogram.snapshot(), meter: self.meter.snapshot() })
    }
    fn std_dev(&self) -> f64 {
        self.histogram.std_dev()
    }
    fn stop(&self) {
        self.meter.stop()
    }
    fn sum(&self) -> i64 {
        self.histogram.sum()
    }
    fn time(&self, f: &mut dyn FnMut()) {
        let ts = Instant::now();
        f();
        self.update(ts.elapsed());
    }
    fn update(&self, d: Duration) {
        let _g = self.mutex.lock().unwrap_or_else(|e| e.into_inner());
        self.histogram.update(d.as_nanos() as i64);
        self.meter.mark(1);
    }
    fn update_since(&self, ts: Instant) {
        let _g = self.mutex.lock().unwrap_or_else(|e| e.into_inner());
        self.histogram.update(ts.elapsed().as_nanos() as i64);
        self.meter.mark(1);
    }
    fn variance(&self) -> f64 {
        self.histogram.variance()
    }
}

/// Go `TimerSnapshot`.
pub struct TimerSnapshot {
    histogram: Arc<dyn Histogram>,
    meter: Arc<dyn Meter>,
}

impl Timer for TimerSnapshot {
    fn count(&self) -> i64 {
        self.histogram.count()
    }
    fn max(&self) -> i64 {
        self.histogram.max()
    }
    fn mean(&self) -> f64 {
        self.histogram.mean()
    }
    fn min(&self) -> i64 {
        self.histogram.min()
    }
    fn percentile(&self, p: f64) -> f64 {
        self.histogram.percentile(p)
    }
    fn percentiles(&self, ps: &[f64]) -> Vec<f64> {
        self.histogram.percentiles(ps)
    }
    fn rate1(&self) -> f64 {
        self.meter.rate1()
    }
    fn rate5(&self) -> f64 {
        self.meter.rate5()
    }
    fn rate15(&self) -> f64 {
        self.meter.rate15()
    }
    fn rate_mean(&self) -> f64 {
        self.meter.rate_mean()
    }
    fn snapshot(&self) -> Arc<dyn Timer> {
        Arc::new(TimerSnapshot { histogram: self.histogram.clone(), meter: self.meter.clone() })
    }
    fn std_dev(&self) -> f64 {
        self.histogram.std_dev()
    }
    fn stop(&self) {}
    fn sum(&self) -> i64 {
        self.histogram.sum()
    }
    fn time(&self, _f: &mut dyn FnMut()) {
        panic!("Time called on a TimerSnapshot");
    }
    fn update(&self, _d: Duration) {
        panic!("Update called on a TimerSnapshot");
    }
    fn update_since(&self, _t: Instant) {
        panic!("UpdateSince called on a TimerSnapshot");
    }
    fn variance(&self) -> f64 {
        self.histogram.variance()
    }
}

/// Go `NewCustomTimer`.
pub fn new_custom_timer(h: Arc<dyn Histogram>, m: Arc<dyn Meter>) -> Arc<dyn Timer> {
    if !enabled() {
        return Arc::new(NilTimer);
    }
    Arc::new(StandardTimer { histogram: h, meter: m, mutex: Mutex::new(()) })
}

/// Go `NewTimer`: a `NilTimer` unless metrics are enabled; otherwise an exponentially
/// decaying sample (reservoir 1028, alpha 0.015) with a registered meter.
pub fn new_timer() -> Arc<dyn Timer> {
    if !enabled() {
        return Arc::new(NilTimer);
    }
    Arc::new(StandardTimer { histogram: new_histogram(ExpDecaySample::new(1028, 0.015)), meter: new_meter(), mutex: Mutex::new(()) })
}

/// Go `GetOrRegisterTimer`.
pub fn get_or_register_timer(name: &str, r: Option<&dyn Registry>) -> Arc<dyn Timer> {
    with_registry(r, |r| match r.get_or_register(name, &|| Metric::Timer(new_timer())) {
        Metric::Timer(t) => t,
        other => panic!("interface conversion: {} is not metrics.Timer", other.type_name()),
    })
}

/// Go `NewRegisteredTimer`.
pub fn new_registered_timer(name: &str, r: Option<&dyn Registry>) -> Arc<dyn Timer> {
    let t = new_timer();
    with_registry(r, |r| {
        let _ = r.register(name, Metric::Timer(t.clone()));
    });
    t
}
