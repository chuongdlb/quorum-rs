//! Port of `p2p/metrics.go`: traffic meters. Metrics are disabled in this port, so every
//! meter is a no-op behind the [`Meter`] trait; a real backend can be installed with
//! [`set_meter_factory`].

use std::sync::{Arc, OnceLock};

pub const INGRESS_METER_NAME: &str = "p2p/ingress";
pub const EGRESS_METER_NAME: &str = "p2p/egress";

/// Go `metrics.Meter` (only the `Mark` operation is used by p2p).
pub trait Meter: Send + Sync {
    fn mark(&self, n: i64);
}

/// Go `metrics.Gauge`.
pub trait Gauge: Send + Sync {
    fn inc(&self, n: i64);
    fn dec(&self, n: i64);
    /// Go `Gauge.Update`: sets the value.
    fn update(&self, v: i64);
}

/// Go `metrics.Histogram` (only `Update` is used by p2p).
pub trait Histogram: Send + Sync {
    fn update(&self, v: i64);
}

struct Noop;
impl Histogram for Noop {
    fn update(&self, _v: i64) {}
}
impl Meter for Noop {
    fn mark(&self, _n: i64) {}
}
impl Gauge for Noop {
    fn inc(&self, _n: i64) {}
    fn dec(&self, _n: i64) {}
    fn update(&self, _v: i64) {}
}

/// Provides meters by name (`metrics.GetOrRegisterMeter`).
pub trait MeterFactory: Send + Sync {
    fn meter(&self, name: &str) -> Arc<dyn Meter>;
    fn gauge(&self, name: &str) -> Arc<dyn Gauge>;
    /// `metrics.GetOrRegisterHistogramLazy` with a resetting exponentially decaying sample
    /// (1028 reservoir, alpha 0.015), the sampler `p2p/tracker` uses.
    fn histogram(&self, _name: &str) -> Arc<dyn Histogram> {
        Arc::new(Noop)
    }
}

static FACTORY: OnceLock<Arc<dyn MeterFactory>> = OnceLock::new();

/// Installs a metrics backend; may be called once. Returns false if one is already set.
pub fn set_meter_factory(f: Arc<dyn MeterFactory>) -> bool {
    FACTORY.set(f).is_ok()
}

/// Go `metrics.Enabled`.
pub fn enabled() -> bool {
    FACTORY.get().is_some()
}

pub fn meter(name: &str) -> Arc<dyn Meter> {
    match FACTORY.get() {
        Some(f) => f.meter(name),
        None => Arc::new(Noop),
    }
}

pub fn gauge(name: &str) -> Arc<dyn Gauge> {
    match FACTORY.get() {
        Some(f) => f.gauge(name),
        None => Arc::new(Noop),
    }
}

pub fn histogram(name: &str) -> Arc<dyn Histogram> {
    match FACTORY.get() {
        Some(f) => f.histogram(name),
        None => Arc::new(Noop),
    }
}
