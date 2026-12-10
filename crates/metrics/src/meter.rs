//! Port of `metrics/meter.go`: meters and the arbiter that ticks them every five seconds.

use crate::ewma::{new_ewma1, new_ewma15, new_ewma5, Ewma};
use crate::registry::{with_registry, Metric, Registry};
use crate::enabled;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

/// Go `Meter`: counts events to produce exponentially-weighted moving average rates at
/// one-, five- and fifteen-minutes and a mean rate.
pub trait Meter: Send + Sync {
    fn count(&self) -> i64;
    fn mark(&self, n: i64);
    fn rate1(&self) -> f64;
    fn rate5(&self) -> f64;
    fn rate15(&self) -> f64;
    fn rate_mean(&self) -> f64;
    fn snapshot(&self) -> Arc<dyn Meter>;
    fn stop(&self);
}

/// Go `NilMeter`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NilMeter;

impl Meter for NilMeter {
    fn count(&self) -> i64 {
        0
    }
    fn mark(&self, _n: i64) {}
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
    fn snapshot(&self) -> Arc<dyn Meter> {
        Arc::new(NilMeter)
    }
    fn stop(&self) {}
}

/// Go `MeterSnapshot`.
#[derive(Clone, Copy, Debug, Default)]
pub struct MeterSnapshot {
    pub temp: i64,
    pub count: i64,
    pub rate1: f64,
    pub rate5: f64,
    pub rate15: f64,
    pub rate_mean: f64,
}

impl Meter for MeterSnapshot {
    fn count(&self) -> i64 {
        self.count
    }
    fn mark(&self, _n: i64) {
        panic!("Mark called on a MeterSnapshot");
    }
    fn rate1(&self) -> f64 {
        self.rate1
    }
    fn rate5(&self) -> f64 {
        self.rate5
    }
    fn rate15(&self) -> f64 {
        self.rate15
    }
    fn rate_mean(&self) -> f64 {
        self.rate_mean
    }
    fn snapshot(&self) -> Arc<dyn Meter> {
        Arc::new(*self)
    }
    fn stop(&self) {}
}

/// Go `StandardMeter`.
pub struct StandardMeter {
    temp: AtomicI64,
    lock: RwLock<MeterSnapshot>,
    a1: Arc<dyn Ewma>,
    a5: Arc<dyn Ewma>,
    a15: Arc<dyn Ewma>,
    start_time: Instant,
    stopped: AtomicBool,
}

impl StandardMeter {
    /// Go `newStandardMeter`: not registered with the arbiter.
    pub fn new_untracked() -> StandardMeter {
        StandardMeter {
            temp: AtomicI64::new(0),
            lock: RwLock::new(MeterSnapshot::default()),
            a1: new_ewma1(),
            a5: new_ewma5(),
            a15: new_ewma15(),
            start_time: Instant::now(),
            stopped: AtomicBool::new(false),
        }
    }

    fn update_snapshot(&self, snap: &mut MeterSnapshot) {
        snap.rate1 = self.a1.rate();
        snap.rate5 = self.a5.rate();
        snap.rate15 = self.a15.rate();
        snap.rate_mean = snap.count as f64 / self.start_time.elapsed().as_secs_f64();
    }

    fn update_meter(&self, snap: &mut MeterSnapshot) {
        let n = self.temp.swap(0, Ordering::SeqCst);
        snap.count = snap.count.wrapping_add(n);
        self.a1.update(n);
        self.a5.update(n);
        self.a15.update(n);
    }

    /// Go `tick`: run by the arbiter every five seconds (exposed for tests).
    pub fn tick(&self) {
        let mut snap = self.lock.write().unwrap_or_else(|e| e.into_inner());
        self.update_meter(&mut snap);
        self.a1.tick();
        self.a5.tick();
        self.a15.tick();
        self.update_snapshot(&mut snap);
    }
}

impl Meter for StandardMeter {
    fn count(&self) -> i64 {
        let mut snap = self.lock.write().unwrap_or_else(|e| e.into_inner());
        self.update_meter(&mut snap);
        snap.count
    }
    fn mark(&self, n: i64) {
        self.temp.fetch_add(n, Ordering::SeqCst);
    }
    fn rate1(&self) -> f64 {
        self.lock.read().unwrap_or_else(|e| e.into_inner()).rate1
    }
    fn rate5(&self) -> f64 {
        self.lock.read().unwrap_or_else(|e| e.into_inner()).rate5
    }
    fn rate15(&self) -> f64 {
        self.lock.read().unwrap_or_else(|e| e.into_inner()).rate15
    }
    fn rate_mean(&self) -> f64 {
        self.lock.read().unwrap_or_else(|e| e.into_inner()).rate_mean
    }
    fn snapshot(&self) -> Arc<dyn Meter> {
        let mut s = *self.lock.read().unwrap_or_else(|e| e.into_inner());
        s.temp = self.temp.load(Ordering::SeqCst);
        Arc::new(s)
    }
    fn stop(&self) {
        // An untracked meter is not known to the arbiter; just remember it was stopped.
        self.stopped.store(true, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------------------
// Arbiter
// ---------------------------------------------------------------------------------------

struct Arbiter {
    started: bool,
    meters: Vec<Weak<StandardMeterHandle>>,
}

/// A meter reachable from the arbiter. The arbiter holds weak references so that dropped
/// meters are reclaimed (Go keeps them alive until `Stop`).
pub struct StandardMeterHandle {
    inner: StandardMeter,
}

impl std::ops::Deref for StandardMeterHandle {
    type Target = StandardMeter;
    fn deref(&self) -> &StandardMeter {
        &self.inner
    }
}

impl Meter for StandardMeterHandle {
    fn count(&self) -> i64 {
        self.inner.count()
    }
    fn mark(&self, n: i64) {
        self.inner.mark(n)
    }
    fn rate1(&self) -> f64 {
        self.inner.rate1()
    }
    fn rate5(&self) -> f64 {
        self.inner.rate5()
    }
    fn rate15(&self) -> f64 {
        self.inner.rate15()
    }
    fn rate_mean(&self) -> f64 {
        self.inner.rate_mean()
    }
    fn snapshot(&self) -> Arc<dyn Meter> {
        self.inner.snapshot()
    }
    fn stop(&self) {
        if !self.inner.stopped.swap(true, Ordering::SeqCst) {
            arbiter().lock().unwrap_or_else(|e| e.into_inner()).meters.retain(|w| match w.upgrade() {
                Some(m) => !std::ptr::eq(&m.inner, &self.inner),
                None => false,
            });
        }
    }
}

fn arbiter() -> &'static Mutex<Arbiter> {
    static A: std::sync::OnceLock<Mutex<Arbiter>> = std::sync::OnceLock::new();
    A.get_or_init(|| Mutex::new(Arbiter { started: false, meters: Vec::new() }))
}

/// Go `tickMeters`: ticks every registered meter once.
pub fn tick_meters() {
    let meters: Vec<Arc<StandardMeterHandle>> = {
        let mut a = arbiter().lock().unwrap_or_else(|e| e.into_inner());
        a.meters.retain(|w| w.strong_count() > 0);
        a.meters.iter().filter_map(|w| w.upgrade()).collect()
    };
    for m in meters {
        m.inner.tick();
    }
}

fn track(m: StandardMeter) -> Arc<dyn Meter> {
    let h = Arc::new(StandardMeterHandle { inner: m });
    let mut a = arbiter().lock().unwrap_or_else(|e| e.into_inner());
    a.meters.push(Arc::downgrade(&h));
    if !a.started {
        a.started = true;
        std::thread::Builder::new()
            .name("metrics-arbiter".into())
            .spawn(|| loop {
                std::thread::sleep(Duration::from_secs(5));
                tick_meters();
            })
            .expect("spawn meter arbiter");
    }
    h
}

/// Go `NewMeter`: a `NilMeter` unless metrics are enabled.
pub fn new_meter() -> Arc<dyn Meter> {
    if !enabled() {
        return Arc::new(NilMeter);
    }
    track(StandardMeter::new_untracked())
}

/// Go `NewMeterForced`.
pub fn new_meter_forced() -> Arc<dyn Meter> {
    track(StandardMeter::new_untracked())
}

/// Go `GetOrRegisterMeter`.
pub fn get_or_register_meter(name: &str, r: Option<&dyn Registry>) -> Arc<dyn Meter> {
    with_registry(r, |r| match r.get_or_register(name, &|| Metric::Meter(new_meter())) {
        Metric::Meter(m) => m,
        other => panic!("interface conversion: {} is not metrics.Meter", other.type_name()),
    })
}

/// Go `GetOrRegisterMeterForced`.
pub fn get_or_register_meter_forced(name: &str, r: Option<&dyn Registry>) -> Arc<dyn Meter> {
    with_registry(r, |r| match r.get_or_register(name, &|| Metric::Meter(new_meter_forced())) {
        Metric::Meter(m) => m,
        other => panic!("interface conversion: {} is not metrics.Meter", other.type_name()),
    })
}

/// Go `NewRegisteredMeter`.
pub fn new_registered_meter(name: &str, r: Option<&dyn Registry>) -> Arc<dyn Meter> {
    let m = new_meter();
    with_registry(r, |r| {
        let _ = r.register(name, Metric::Meter(m.clone()));
    });
    m
}

/// Go `NewRegisteredMeterForced`.
pub fn new_registered_meter_forced(name: &str, r: Option<&dyn Registry>) -> Arc<dyn Meter> {
    let m = new_meter_forced();
    with_registry(r, |r| {
        let _ = r.register(name, Metric::Meter(m.clone()));
    });
    m
}

/// Test hook: whether the arbiter currently ticks `m` (Go tests inspect `len(arbiter.meters)`).
#[doc(hidden)]
pub fn __arbiter_tracks(m: &Arc<dyn Meter>) -> bool {
    let target = Arc::as_ptr(m) as *const ();
    arbiter().lock().unwrap_or_else(|e| e.into_inner()).meters.iter().any(|w| w.upgrade().map(|h| Arc::as_ptr(&h) as *const () == target).unwrap_or(false))
}
