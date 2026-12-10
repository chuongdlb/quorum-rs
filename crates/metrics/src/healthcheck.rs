//! Port of `metrics/healthcheck.go`.

use crate::enabled;
use std::sync::{Arc, Mutex};

/// Go `Healthcheck`. The `error` is carried as its text.
pub trait Healthcheck: Send + Sync {
    fn check(&self);
    fn error(&self) -> Option<String>;
    fn healthy(&self);
    fn unhealthy(&self, err: String);
}

/// Go `NilHealthcheck`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NilHealthcheck;

impl Healthcheck for NilHealthcheck {
    fn check(&self) {}
    fn error(&self) -> Option<String> {
        None
    }
    fn healthy(&self) {}
    fn unhealthy(&self, _err: String) {}
}

/// Go `StandardHealthcheck`.
pub struct StandardHealthcheck {
    err: Mutex<Option<String>>,
    f: Box<dyn Fn(&dyn Healthcheck) + Send + Sync>,
}

impl Healthcheck for StandardHealthcheck {
    fn check(&self) {
        (self.f)(self)
    }
    fn error(&self) -> Option<String> {
        self.err.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn healthy(&self) {
        *self.err.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    fn unhealthy(&self, err: String) {
        *self.err.lock().unwrap_or_else(|e| e.into_inner()) = Some(err);
    }
}

/// Go `NewHealthcheck`: a `NilHealthcheck` when metrics are disabled.
pub fn new_healthcheck(f: impl Fn(&dyn Healthcheck) + Send + Sync + 'static) -> Arc<dyn Healthcheck> {
    if !enabled() {
        return Arc::new(NilHealthcheck);
    }
    Arc::new(StandardHealthcheck { err: Mutex::new(None), f: Box::new(f) })
}
