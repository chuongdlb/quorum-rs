//! Port of `metrics/histogram.go`.

use crate::enabled;
use crate::registry::{with_registry, Metric, Registry};
use crate::sample::{NilSample, Sample, SampleSnapshot};
use std::sync::Arc;

/// Go `Histogram`: calculates distribution statistics from a series of int64 values.
pub trait Histogram: Send + Sync {
    fn clear(&self);
    fn count(&self) -> i64;
    fn max(&self) -> i64;
    fn mean(&self) -> f64;
    fn min(&self) -> i64;
    fn percentile(&self, p: f64) -> f64;
    fn percentiles(&self, ps: &[f64]) -> Vec<f64>;
    /// Go `Sample()`.
    fn sample(&self) -> Arc<dyn Sample>;
    fn snapshot(&self) -> Arc<dyn Histogram>;
    fn std_dev(&self) -> f64;
    fn sum(&self) -> i64;
    fn update(&self, v: i64);
    fn variance(&self) -> f64;
}

/// Go `NilHistogram`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NilHistogram;

impl Histogram for NilHistogram {
    fn clear(&self) {}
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
    fn sample(&self) -> Arc<dyn Sample> {
        Arc::new(NilSample)
    }
    fn snapshot(&self) -> Arc<dyn Histogram> {
        Arc::new(NilHistogram)
    }
    fn std_dev(&self) -> f64 {
        0.0
    }
    fn sum(&self) -> i64 {
        0
    }
    fn update(&self, _v: i64) {}
    fn variance(&self) -> f64 {
        0.0
    }
}

/// Go `StandardHistogram`.
pub struct StandardHistogram {
    sample: Arc<dyn Sample>,
}

impl Histogram for StandardHistogram {
    fn clear(&self) {
        self.sample.clear()
    }
    fn count(&self) -> i64 {
        self.sample.count()
    }
    fn max(&self) -> i64 {
        self.sample.max()
    }
    fn mean(&self) -> f64 {
        self.sample.mean()
    }
    fn min(&self) -> i64 {
        self.sample.min()
    }
    fn percentile(&self, p: f64) -> f64 {
        self.sample.percentile(p)
    }
    fn percentiles(&self, ps: &[f64]) -> Vec<f64> {
        self.sample.percentiles(ps)
    }
    fn sample(&self) -> Arc<dyn Sample> {
        self.sample.clone()
    }
    fn snapshot(&self) -> Arc<dyn Histogram> {
        Arc::new(HistogramSnapshot { sample: Arc::new(self.sample.snapshot()) })
    }
    fn std_dev(&self) -> f64 {
        self.sample.std_dev()
    }
    fn sum(&self) -> i64 {
        self.sample.sum()
    }
    fn update(&self, v: i64) {
        self.sample.update(v)
    }
    fn variance(&self) -> f64 {
        self.sample.variance()
    }
}

/// Go `HistogramSnapshot`.
pub struct HistogramSnapshot {
    sample: Arc<SampleSnapshot>,
}

impl HistogramSnapshot {
    pub fn new(sample: SampleSnapshot) -> HistogramSnapshot {
        HistogramSnapshot { sample: Arc::new(sample) }
    }
}

impl Histogram for HistogramSnapshot {
    fn clear(&self) {
        panic!("Clear called on a HistogramSnapshot");
    }
    fn count(&self) -> i64 {
        self.sample.count()
    }
    fn max(&self) -> i64 {
        self.sample.max()
    }
    fn mean(&self) -> f64 {
        self.sample.mean()
    }
    fn min(&self) -> i64 {
        self.sample.min()
    }
    fn percentile(&self, p: f64) -> f64 {
        self.sample.percentile(p)
    }
    fn percentiles(&self, ps: &[f64]) -> Vec<f64> {
        self.sample.percentiles(ps)
    }
    fn sample(&self) -> Arc<dyn Sample> {
        self.sample.clone()
    }
    fn snapshot(&self) -> Arc<dyn Histogram> {
        Arc::new(HistogramSnapshot { sample: self.sample.clone() })
    }
    fn std_dev(&self) -> f64 {
        self.sample.std_dev()
    }
    fn sum(&self) -> i64 {
        self.sample.sum()
    }
    fn update(&self, _v: i64) {
        panic!("Update called on a HistogramSnapshot");
    }
    fn variance(&self) -> f64 {
        self.sample.variance()
    }
}

/// Go `NewHistogram`: a `NilHistogram` when metrics are disabled.
pub fn new_histogram(s: Arc<dyn Sample>) -> Arc<dyn Histogram> {
    if !enabled() {
        return Arc::new(NilHistogram);
    }
    Arc::new(StandardHistogram { sample: s })
}

/// Go `GetOrRegisterHistogram`.
pub fn get_or_register_histogram(name: &str, r: Option<&dyn Registry>, s: Arc<dyn Sample>) -> Arc<dyn Histogram> {
    with_registry(r, |r| match r.get_or_register(name, &|| Metric::Histogram(new_histogram(s.clone()))) {
        Metric::Histogram(h) => h,
        other => panic!("interface conversion: {} is not metrics.Histogram", other.type_name()),
    })
}

/// Go `GetOrRegisterHistogramLazy`: the sample is only built when the name is new.
pub fn get_or_register_histogram_lazy(name: &str, r: Option<&dyn Registry>, s: impl Fn() -> Arc<dyn Sample>) -> Arc<dyn Histogram> {
    with_registry(r, |r| match r.get_or_register(name, &|| Metric::Histogram(new_histogram(s()))) {
        Metric::Histogram(h) => h,
        other => panic!("interface conversion: {} is not metrics.Histogram", other.type_name()),
    })
}

/// Go `NewRegisteredHistogram`.
pub fn new_registered_histogram(name: &str, r: Option<&dyn Registry>, s: Arc<dyn Sample>) -> Arc<dyn Histogram> {
    let h = new_histogram(s);
    with_registry(r, |r| {
        let _ = r.register(name, Metric::Histogram(h.clone()));
    });
    h
}
