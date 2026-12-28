//! Bridge from the `log` facade (used by crates.io dependencies) to the root logger, so that
//! their records come out through the root handler in Go's format.

use crate::{root, Call, Lvl};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

struct Bridge;

impl log_facade::Log for Bridge {
    fn enabled(&self, meta: &log_facade::Metadata) -> bool {
        let lvl = match meta.level() {
            log_facade::Level::Error => Lvl::Error,
            log_facade::Level::Warn => Lvl::Warn,
            log_facade::Level::Info => Lvl::Info,
            log_facade::Level::Debug => Lvl::Debug,
            log_facade::Level::Trace => Lvl::Trace,
        };
        root().get_handler().enabled(lvl)
    }

    fn log(&self, rec: &log_facade::Record) {
        let lvl = match rec.level() {
            log_facade::Level::Error => Lvl::Error,
            log_facade::Level::Warn => Lvl::Warn,
            log_facade::Level::Info => Lvl::Info,
            log_facade::Level::Debug => Lvl::Debug,
            log_facade::Level::Trace => Lvl::Trace,
        };
        // Do not format a record the handler would drop (the caller may have already built the
        // arguments when the facade max level allows them).
        if !root().get_handler().enabled(lvl) {
            return;
        }
        let call = Call { file: rec.file_static().unwrap_or("??"), line: rec.line().unwrap_or(0), func: rec.module_path_static().unwrap_or("??") };
        root().write(&rec.args().to_string(), lvl, Vec::new(), call);
    }

    fn flush(&self) {}
}

/// Mirrors a glog verbosity (Go `-verbosity`, default 3 = Info) into the `log` facade max
/// level, so filtered Debug/Trace call sites skip evaluating their arguments. Go's `V(level)`
/// checks run before formatting; the facade's static level check is the equivalent here.
pub fn set_facade_verbosity(verbosity: i64) {
    set_facade_verbosity_with_vmodule(verbosity, None);
}

/// Like `set_facade_verbosity`, but when `--vmodule` is set the facade must not filter out the
/// higher levels before the handler sees them: Go's glog vmodule raises individual files above
/// the global verbosity, and the `log` facade's global filter is checked before `Bridge::enabled`.
pub fn set_facade_verbosity_with_vmodule(verbosity: i64, vmodule: Option<&str>) {
    let mut max = verbosity;
    if let Some(ruleset) = vmodule {
        for rule in ruleset.split(',') {
            let Some((_, lvl)) = rule.split_once('=') else { continue };
            if let Ok(n) = lvl.trim().parse::<i64>() {
                if n > max { max = n; }
            }
        }
    }
    let filter = match max {
        v if v >= 5 => log_facade::LevelFilter::Trace,
        4 => log_facade::LevelFilter::Debug,
        3 => log_facade::LevelFilter::Info,
        2 => log_facade::LevelFilter::Warn,
        1 => log_facade::LevelFilter::Error,
        _ => log_facade::LevelFilter::Off,
    };
    log_facade::set_max_level(filter);
}

/// Installs the bridge as the `log` facade logger and lets every level through (the root
/// handler decides). Returns false only if another facade logger is already installed; calling
/// it again once the bridge is installed is idempotent and returns true. Every caller of the
/// bridge (the node start-up and tests running in one process) needs the same answer, because
/// the facade logger is process-global and cannot be replaced.
pub fn init_facade_bridge() -> bool {
    static BRIDGE: Bridge = Bridge;
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    static INIT_LOCK: Mutex<()> = Mutex::new(());
    let _g = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if INSTALLED.load(Ordering::SeqCst) {
        return true;
    }
    if log_facade::set_logger(&BRIDGE).is_err() {
        return false;
    }
    INSTALLED.store(true, Ordering::SeqCst);
    log_facade::set_max_level(log_facade::LevelFilter::Trace);
    true
}
