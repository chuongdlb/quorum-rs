//! Bridge from the `log` facade (used by crates.io dependencies) to the root logger, so that
//! their records come out through the root handler in Go's format.

use crate::{root, Call, Lvl};

struct Bridge;

impl log_facade::Log for Bridge {
    fn enabled(&self, _: &log_facade::Metadata) -> bool {
        true
    }

    fn log(&self, rec: &log_facade::Record) {
        let lvl = match rec.level() {
            log_facade::Level::Error => Lvl::Error,
            log_facade::Level::Warn => Lvl::Warn,
            log_facade::Level::Info => Lvl::Info,
            log_facade::Level::Debug => Lvl::Debug,
            log_facade::Level::Trace => Lvl::Trace,
        };
        let call = Call { file: rec.file_static().unwrap_or("??"), line: rec.line().unwrap_or(0), func: rec.module_path_static().unwrap_or("??") };
        root().write(&rec.args().to_string(), lvl, Vec::new(), call);
    }

    fn flush(&self) {}
}

/// Installs the bridge as the `log` facade logger and lets every level through (the root
/// handler decides). Returns false if another facade logger is already installed.
pub fn init_facade_bridge() -> bool {
    static BRIDGE: Bridge = Bridge;
    if log_facade::set_logger(&BRIDGE).is_err() {
        return false;
    }
    log_facade::set_max_level(log_facade::LevelFilter::Trace);
    true
}
