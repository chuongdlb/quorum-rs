//! Port of GoQuorum's `metrics` package (go-metrics fork): counters, gauges, meters,
//! histograms, timers, registries and their exporters (`exp`, Prometheus, InfluxDB,
//! Graphite, OpenTSDB, plain text).
//!
//! Metrics are off by default. Like Go, [`enabled`] turns on when the process is started with
//! a `--metrics` argument (or via [`set_enabled`]); while it is off every constructor returns
//! the `Nil*` variant whose operations do nothing, so instrumented code costs one atomic load
//! at construction and a virtual no-op call afterwards.
//!
//! Differences from Go that are visible to users:
//! * `Registry::each` visits metrics in name order; Go's order is random.
//! * `Syslog` and `Librato` reporters, `runtime.MemStats`/GC statistics and the
//!   goroutine count have no Rust counterpart (see `runtime` for the mapping).

pub mod exp;
pub mod gofmt;
pub mod gorand;
pub mod graphite;
pub mod influxdb;
pub mod prometheus;
pub mod runtime;

mod counter;
mod ewma;
mod gauge;
mod healthcheck;
mod histogram;
mod meter;
mod registry;
mod resetting_timer;
mod sample;
mod timer;
mod writer;

pub mod config;

pub use counter::*;
pub use ewma::*;
pub use gauge::*;
pub use healthcheck::*;
pub use histogram::*;
pub use meter::*;
pub use registry::*;
pub use resetting_timer::*;
pub use sample::*;
pub use timer::*;
pub use writer::*;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;

static ENABLED: AtomicBool = AtomicBool::new(false);
static ENABLED_EXPENSIVE: AtomicBool = AtomicBool::new(false);
static INIT: Once = Once::new();

/// The command-line scan of Go's `init`: `(enabled, enabled_expensive)` for `args`. Any
/// argument that equals `metrics` or `metrics.expensive` after trimming leading dashes
/// counts.
pub fn scan_args<I: IntoIterator<Item = String>>(args: I) -> (bool, bool) {
    let (mut on, mut expensive) = (false, false);
    for arg in args {
        let flag = arg.trim_start_matches('-');
        if flag == "metrics" {
            on = true;
        }
        if flag == "metrics.expensive" {
            expensive = true;
        }
    }
    (on, expensive)
}

/// Go's `init`: scans the command line for `metrics` and `metrics.expensive` flags.
fn init_flags() {
    INIT.call_once(|| {
        let (on, expensive) = scan_args(std::env::args());
        if on {
            quorum_log::info!("Enabling metrics collection");
            ENABLED.store(true, Ordering::SeqCst);
        }
        if expensive {
            quorum_log::info!("Enabling expensive metrics collection");
            ENABLED_EXPENSIVE.store(true, Ordering::SeqCst);
        }
    });
}

/// Go `metrics.Enabled`.
pub fn enabled() -> bool {
    init_flags();
    ENABLED.load(Ordering::Relaxed)
}

/// Sets Go's `metrics.Enabled`.
pub fn set_enabled(v: bool) {
    init_flags();
    ENABLED.store(v, Ordering::SeqCst);
}

/// Go `metrics.EnabledExpensive`.
pub fn enabled_expensive() -> bool {
    init_flags();
    ENABLED_EXPENSIVE.load(Ordering::Relaxed)
}

/// Sets Go's `metrics.EnabledExpensive`.
pub fn set_enabled_expensive(v: bool) {
    init_flags();
    ENABLED_EXPENSIVE.store(v, Ordering::SeqCst);
}

pub use runtime::collect_process_metrics;

pub(crate) use gorand::{rand_f64, rand_int63n};
pub use gorand::{rand_f64_global, rand_seed};
