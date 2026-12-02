//! Port of `metrics/gauge.go` and `metrics/gauge_float64.go`.

use crate::registry::{with_registry, Metric, Registry};
use crate::enabled;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

/// Go `Gauge`: an int64 value that can be set arbitrarily.
pub trait Gauge: Send + Sync {
    fn snapshot(&self) -> Arc<dyn Gauge>;
    fn update(&self, v: i64);
    fn dec(&self, i: i64);
    fn inc(&self, i: i64);
    fn value(&self) -> i64;
}

/// Go `NilGauge`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NilGauge;

impl Gauge for NilGauge {
    fn snapshot(&self) -> Arc<dyn Gauge> {
        Arc::new(NilGauge)
    }
    fn update(&self, _v: i64) {}
    fn dec(&self, _i: i64) {}
    fn inc(&self, _i: i64) {}
    fn value(&self) -> i64 {
        0
    }
}

/// Go `StandardGauge`.
#[derive(Debug, Default)]
pub struct StandardGauge {
    value: AtomicI64,
}

impl Gauge for StandardGauge {
    fn snapshot(&self) -> Arc<dyn Gauge> {
        Arc::new(GaugeSnapshot(self.value()))
    }
    fn update(&self, v: i64) {
        self.value.store(v, Ordering::SeqCst);
    }
    fn dec(&self, i: i64) {
        self.value.fetch_add(i.wrapping_neg(), Ordering::SeqCst);
    }
    fn inc(&self, i: i64) {
        self.value.fetch_add(i, Ordering::SeqCst);
    }
    fn value(&self) -> i64 {
        self.value.load(Ordering::SeqCst)
    }
}

/// Go `GaugeSnapshot`.
#[derive(Clone, Copy, Debug)]
pub struct GaugeSnapshot(pub i64);

impl Gauge for GaugeSnapshot {
    fn snapshot(&self) -> Arc<dyn Gauge> {
        Arc::new(*self)
    }
    fn update(&self, _v: i64) {
        panic!("Update called on a GaugeSnapshot");
    }
    fn dec(&self, _i: i64) {
        panic!("Dec called on a GaugeSnapshot");
    }
    fn inc(&self, _i: i64) {
        panic!("Inc called on a GaugeSnapshot");
    }
    fn value(&self) -> i64 {
        self.0
    }
}

/// Go `FunctionalGauge`: the value is computed by a callback.
pub struct FunctionalGauge {
    value: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl Gauge for FunctionalGauge {
    fn snapshot(&self) -> Arc<dyn Gauge> {
        Arc::new(GaugeSnapshot(self.value()))
    }
    fn update(&self, _v: i64) {
        panic!("Update called on a FunctionalGauge");
    }
    fn dec(&self, _i: i64) {
        panic!("Dec called on a FunctionalGauge");
    }
    fn inc(&self, _i: i64) {
        panic!("Inc called on a FunctionalGauge");
    }
    fn value(&self) -> i64 {
        (self.value)()
    }
}

/// Go `NewGauge`.
pub fn new_gauge() -> Arc<dyn Gauge> {
    if !enabled() {
        return Arc::new(NilGauge);
    }
    Arc::new(StandardGauge::default())
}

/// Go `NewFunctionalGauge`.
pub fn new_functional_gauge(f: impl Fn() -> i64 + Send + Sync + 'static) -> Arc<dyn Gauge> {
    if !enabled() {
        return Arc::new(NilGauge);
    }
    Arc::new(FunctionalGauge { value: Box::new(f) })
}

/// Go `GetOrRegisterGauge`.
pub fn get_or_register_gauge(name: &str, r: Option<&dyn Registry>) -> Arc<dyn Gauge> {
    with_registry(r, |r| match r.get_or_register(name, &|| Metric::Gauge(new_gauge())) {
        Metric::Gauge(g) => g,
        other => panic!("interface conversion: {} is not metrics.Gauge", other.type_name()),
    })
}

/// Go `NewRegisteredGauge`.
pub fn new_registered_gauge(name: &str, r: Option<&dyn Registry>) -> Arc<dyn Gauge> {
    let g = new_gauge();
    with_registry(r, |r| {
        let _ = r.register(name, Metric::Gauge(g.clone()));
    });
    g
}

/// Go `NewRegisteredFunctionalGauge`.
pub fn new_registered_functional_gauge(name: &str, r: Option<&dyn Registry>, f: impl Fn() -> i64 + Send + Sync + 'static) -> Arc<dyn Gauge> {
    let g = new_functional_gauge(f);
    with_registry(r, |r| {
        let _ = r.register(name, Metric::Gauge(g.clone()));
    });
    g
}

// ---------------------------------------------------------------------------------------
// GaugeFloat64
// ---------------------------------------------------------------------------------------

/// Go `GaugeFloat64`.
pub trait GaugeFloat64: Send + Sync {
    fn snapshot(&self) -> Arc<dyn GaugeFloat64>;
    fn update(&self, v: f64);
    fn value(&self) -> f64;
}

/// Go `NilGaugeFloat64`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NilGaugeFloat64;

impl GaugeFloat64 for NilGaugeFloat64 {
    fn snapshot(&self) -> Arc<dyn GaugeFloat64> {
        Arc::new(NilGaugeFloat64)
    }
    fn update(&self, _v: f64) {}
    fn value(&self) -> f64 {
        0.0
    }
}

/// Go `StandardGaugeFloat64`.
#[derive(Debug, Default)]
pub struct StandardGaugeFloat64 {
    value: Mutex<f64>,
}

impl GaugeFloat64 for StandardGaugeFloat64 {
    fn snapshot(&self) -> Arc<dyn GaugeFloat64> {
        Arc::new(GaugeFloat64Snapshot(self.value()))
    }
    fn update(&self, v: f64) {
        *self.value.lock().unwrap_or_else(|e| e.into_inner()) = v;
    }
    fn value(&self) -> f64 {
        *self.value.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Go `GaugeFloat64Snapshot`.
#[derive(Clone, Copy, Debug)]
pub struct GaugeFloat64Snapshot(pub f64);

impl GaugeFloat64 for GaugeFloat64Snapshot {
    fn snapshot(&self) -> Arc<dyn GaugeFloat64> {
        Arc::new(*self)
    }
    fn update(&self, _v: f64) {
        panic!("Update called on a GaugeFloat64Snapshot");
    }
    fn value(&self) -> f64 {
        self.0
    }
}

/// Go `FunctionalGaugeFloat64`.
pub struct FunctionalGaugeFloat64 {
    value: Box<dyn Fn() -> f64 + Send + Sync>,
}

impl GaugeFloat64 for FunctionalGaugeFloat64 {
    fn snapshot(&self) -> Arc<dyn GaugeFloat64> {
        Arc::new(GaugeFloat64Snapshot(self.value()))
    }
    fn update(&self, _v: f64) {
        panic!("Update called on a FunctionalGaugeFloat64");
    }
    fn value(&self) -> f64 {
        (self.value)()
    }
}

/// Go `NewGaugeFloat64`.
pub fn new_gauge_float64() -> Arc<dyn GaugeFloat64> {
    if !enabled() {
        return Arc::new(NilGaugeFloat64);
    }
    Arc::new(StandardGaugeFloat64::default())
}

/// Go `NewFunctionalGaugeFloat64`.
pub fn new_functional_gauge_float64(f: impl Fn() -> f64 + Send + Sync + 'static) -> Arc<dyn GaugeFloat64> {
    if !enabled() {
        return Arc::new(NilGaugeFloat64);
    }
    Arc::new(FunctionalGaugeFloat64 { value: Box::new(f) })
}

/// Go `GetOrRegisterGaugeFloat64`. (Go passes `NewGaugeFloat64()` evaluated once rather
/// than the constructor; the observable difference is only which instance is stored.)
pub fn get_or_register_gauge_float64(name: &str, r: Option<&dyn Registry>) -> Arc<dyn GaugeFloat64> {
    let g = new_gauge_float64();
    with_registry(r, |r| match r.get_or_register(name, &|| Metric::GaugeFloat64(g.clone())) {
        Metric::GaugeFloat64(g) => g,
        other => panic!("interface conversion: {} is not metrics.GaugeFloat64", other.type_name()),
    })
}

/// Go `NewRegisteredGaugeFloat64`.
pub fn new_registered_gauge_float64(name: &str, r: Option<&dyn Registry>) -> Arc<dyn GaugeFloat64> {
    let g = new_gauge_float64();
    with_registry(r, |r| {
        let _ = r.register(name, Metric::GaugeFloat64(g.clone()));
    });
    g
}

/// Go `NewRegisteredFunctionalGaugeFloat64`.
pub fn new_registered_functional_gauge_float64(name: &str, r: Option<&dyn Registry>, f: impl Fn() -> f64 + Send + Sync + 'static) -> Arc<dyn GaugeFloat64> {
    let g = new_functional_gauge_float64(f);
    with_registry(r, |r| {
        let _ = r.register(name, Metric::GaugeFloat64(g.clone()));
    });
    g
}
