//! Port of `metrics/counter.go`.

use crate::registry::{Metric, Registry};
use crate::enabled;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

/// Go `Counter`: an int64 that can be incremented and decremented.
pub trait Counter: Send + Sync {
    fn clear(&self);
    fn count(&self) -> i64;
    fn dec(&self, i: i64);
    fn inc(&self, i: i64);
    fn snapshot(&self) -> Arc<dyn Counter>;
}

/// Go `NilCounter`: every operation is a no-op (zero cost when metrics are disabled).
#[derive(Clone, Copy, Debug, Default)]
pub struct NilCounter;

impl Counter for NilCounter {
    fn clear(&self) {}
    fn count(&self) -> i64 {
        0
    }
    fn dec(&self, _i: i64) {}
    fn inc(&self, _i: i64) {}
    fn snapshot(&self) -> Arc<dyn Counter> {
        Arc::new(NilCounter)
    }
}

/// Go `StandardCounter`.
#[derive(Debug, Default)]
pub struct StandardCounter {
    count: AtomicI64,
}

impl Counter for StandardCounter {
    fn clear(&self) {
        self.count.store(0, Ordering::SeqCst);
    }
    fn count(&self) -> i64 {
        self.count.load(Ordering::SeqCst)
    }
    fn dec(&self, i: i64) {
        self.count.fetch_add(i.wrapping_neg(), Ordering::SeqCst);
    }
    fn inc(&self, i: i64) {
        self.count.fetch_add(i, Ordering::SeqCst);
    }
    fn snapshot(&self) -> Arc<dyn Counter> {
        Arc::new(CounterSnapshot(self.count()))
    }
}

/// Go `CounterSnapshot`: a read-only copy; the mutators panic like Go's.
#[derive(Clone, Copy, Debug)]
pub struct CounterSnapshot(pub i64);

impl Counter for CounterSnapshot {
    fn clear(&self) {
        panic!("Clear called on a CounterSnapshot");
    }
    fn count(&self) -> i64 {
        self.0
    }
    fn dec(&self, _i: i64) {
        panic!("Dec called on a CounterSnapshot");
    }
    fn inc(&self, _i: i64) {
        panic!("Inc called on a CounterSnapshot");
    }
    fn snapshot(&self) -> Arc<dyn Counter> {
        Arc::new(*self)
    }
}

/// Go `NewCounter`: a `NilCounter` unless metrics are enabled.
pub fn new_counter() -> Arc<dyn Counter> {
    if !enabled() {
        return Arc::new(NilCounter);
    }
    Arc::new(StandardCounter::default())
}

/// Go `NewCounterForced`: a real counter even when metrics are disabled.
pub fn new_counter_forced() -> Arc<dyn Counter> {
    Arc::new(StandardCounter::default())
}

/// Go `GetOrRegisterCounter`; `r == None` means the default registry. Panics if the name is
/// registered with another metric type (Go's failed type assertion).
pub fn get_or_register_counter(name: &str, r: Option<&dyn Registry>) -> Arc<dyn Counter> {
    crate::registry::with_registry(r, |r| match r.get_or_register(name, &|| Metric::Counter(new_counter())) {
        Metric::Counter(c) => c,
        other => panic!("interface conversion: {} is not metrics.Counter", other.type_name()),
    })
}

/// Go `GetOrRegisterCounterForced`.
pub fn get_or_register_counter_forced(name: &str, r: Option<&dyn Registry>) -> Arc<dyn Counter> {
    crate::registry::with_registry(r, |r| match r.get_or_register(name, &|| Metric::Counter(new_counter_forced())) {
        Metric::Counter(c) => c,
        other => panic!("interface conversion: {} is not metrics.Counter", other.type_name()),
    })
}

/// Go `NewRegisteredCounter` (the registration error is ignored, as in Go).
pub fn new_registered_counter(name: &str, r: Option<&dyn Registry>) -> Arc<dyn Counter> {
    let c = new_counter();
    crate::registry::with_registry(r, |r| {
        let _ = r.register(name, Metric::Counter(c.clone()));
    });
    c
}

/// Go `NewRegisteredCounterForced`.
pub fn new_registered_counter_forced(name: &str, r: Option<&dyn Registry>) -> Arc<dyn Counter> {
    let c = new_counter_forced();
    crate::registry::with_registry(r, |r| {
        let _ = r.register(name, Metric::Counter(c.clone()));
    });
    c
}
