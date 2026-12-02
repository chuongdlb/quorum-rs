//! A minimal logging hook standing in for go-ethereum's `log` package. The embedding
//! application installs a sink with [`set_logger`]; without one all messages are dropped.

use std::sync::OnceLock;

/// Log levels of go-ethereum's `log` package.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

type Sink = Box<dyn Fn(Level, &str, &[(&str, String)]) + Send + Sync>;

static SINK: OnceLock<Sink> = OnceLock::new();

/// Installs the process-wide log sink. Only the first call has an effect.
pub fn set_logger(f: impl Fn(Level, &str, &[(&str, String)]) + Send + Sync + 'static) {
    let _ = SINK.set(Box::new(f));
}

/// Emits a log record (Go `log.Info(msg, ctx...)` etc.).
pub fn log(level: Level, msg: &str, ctx: &[(&str, String)]) {
    if let Some(s) = SINK.get() {
        s(level, msg, ctx);
    }
}

pub fn trace(msg: &str, ctx: &[(&str, String)]) {
    log(Level::Trace, msg, ctx)
}
pub fn debug(msg: &str, ctx: &[(&str, String)]) {
    log(Level::Debug, msg, ctx)
}
pub fn info(msg: &str, ctx: &[(&str, String)]) {
    log(Level::Info, msg, ctx)
}
pub fn warn(msg: &str, ctx: &[(&str, String)]) {
    log(Level::Warn, msg, ctx)
}
pub fn error(msg: &str, ctx: &[(&str, String)]) {
    log(Level::Error, msg, ctx)
}
