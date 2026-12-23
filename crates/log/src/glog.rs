//! Port of `log/handler_glog.go`: a handler that mimics the filtering features of Google's
//! glog logger: global log levels, per call-site overrides and backtraces at a location.

use crate::handler::{Handler, HandlerError};
use crate::{Lvl, Record};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};

const ERR_VMODULE_SYNTAX: &str = "expect comma-separated list of filename=N";
const ERR_TRACE_SYNTAX: &str = "expect file.go:234";

/// One component of a compiled vmodule pattern (Go builds a regexp:
/// `.*` + (`(/.*)?` | `/<quoted>`)* + optional `/[^/]+\.go` + `$`).
#[derive(Clone, Debug)]
enum Tok {
    OptAny,
    Lit(String),
    FileTail,
}

#[derive(Clone, Debug)]
struct Pattern {
    toks: Vec<Tok>,
    level: Lvl,
}

impl Pattern {
    pub(crate) fn matches(&self, path: &str) -> bool {
        fn go(toks: &[Tok], s: &str) -> bool {
            match toks.split_first() {
                None => s.is_empty(),
                Some((Tok::Lit(l), rest)) => s.strip_prefix(l.as_str()).map(|r| go(rest, r)).unwrap_or(false),
                Some((Tok::OptAny, rest)) => {
                    // (/.*)?: nothing, or a slash followed by anything
                    if go(rest, s) {
                        return true;
                    }
                    s.starts_with('/') && (1..=s.len()).filter(|j| s.is_char_boundary(*j)).any(|j| go(rest, &s[j..]))
                }
                Some((Tok::FileTail, rest)) => {
                    // /[^/]+\.rs
                    let Some(r) = s.strip_prefix('/') else { return false };
                    (1..=r.len()).filter(|j| r.is_char_boundary(*j)).any(|j| {
                        let name = &r[..j];
                        !name.contains('/') && name.ends_with(".rs") && name.len() > 3 && go(rest, &r[j..])
                    })
                }
            }
        }
        // leading `.*`: any prefix
        (0..=path.len()).filter(|i| path.is_char_boundary(*i)).any(|i| go(&self.toks, &path[i..]))
    }
}

struct Inner {
    patterns: Vec<Pattern>,
    /// Cache of call-site pattern evaluations, keyed by (file, line).
    site_cache: HashMap<(&'static str, u32), u32>,
    location: String,
}

/// Go `GlogHandler`.
pub struct GlogHandler {
    origin: RwLock<Arc<dyn Handler>>,
    level: AtomicU32,
    override_: AtomicU32,
    backtrace: AtomicU32,
    inner: RwLock<Inner>,
}

/// Compiles one vmodule pattern (the part before `=`) exactly like `GlogHandler::vmodule`.
#[doc(hidden)]
pub fn __vmodule_matches(pattern: &str, path: &str) -> bool {
    let pat = pattern.strip_suffix(".go").map(|p| format!("{p}.rs")).unwrap_or_else(|| pattern.to_string());
    let mut toks = Vec::new();
    for comp in pat.split('/') {
        if comp == "*" {
            toks.push(Tok::OptAny);
        } else if !comp.is_empty() {
            toks.push(Tok::Lit(format!("/{comp}")));
        }
    }
    if !pat.ends_with(".rs") {
        toks.push(Tok::FileTail);
    }
    Pattern { toks, level: Lvl::Info }.matches(path)
}

impl GlogHandler {
    /// Go `NewGlogHandler`.
    pub fn new(h: Arc<dyn Handler>) -> Arc<GlogHandler> {
        Arc::new(GlogHandler {
            origin: RwLock::new(h),
            level: AtomicU32::new(0),
            override_: AtomicU32::new(0),
            backtrace: AtomicU32::new(0),
            inner: RwLock::new(Inner { patterns: Vec::new(), site_cache: HashMap::new(), location: String::new() }),
        })
    }

    /// Go `SetHandler`: updates the sub-handler.
    pub fn set_handler(&self, nh: Arc<dyn Handler>) {
        *self.origin.write().unwrap() = nh;
    }

    /// Go `Verbosity`: sets the glog verbosity ceiling.
    pub fn verbosity(&self, level: Lvl) {
        self.level.store(level as u32, Ordering::SeqCst);
    }

    /// Go `Verbosity(Lvl(n))` for any integer `n`: Go stores `uint32(level)`, so values above
    /// Trace log everything and negative values wrap to a huge ceiling.
    pub fn verbosity_raw(&self, level: i64) {
        self.level.store(level as u32, Ordering::SeqCst);
    }

    /// Go `Vmodule`: sets the glog verbosity pattern, a comma-separated list of `pattern=N`.
    /// Go matches against `<import path>/<file>.go`; here the file is `quorum/<crate>/<file>.rs`,
    /// so a trailing `.go` in a pattern is accepted as `.rs`.
    pub fn vmodule(&self, ruleset: &str) -> Result<(), String> {
        let mut filter = Vec::new();
        for rule in ruleset.split(',') {
            // Empty strings such as from a trailing comma can be ignored
            if rule.is_empty() {
                continue;
            }
            // Ensure we have a pattern = level filter rule
            let parts: Vec<&str> = rule.split('=').collect();
            if parts.len() != 2 {
                return Err(ERR_VMODULE_SYNTAX.into());
            }
            let (pat, lvl) = (parts[0].trim(), parts[1].trim());
            if pat.is_empty() || lvl.is_empty() {
                return Err(ERR_VMODULE_SYNTAX.into());
            }
            // Parse the level and if correct, assemble the filter rule
            let level: i64 = lvl.parse().map_err(|_| ERR_VMODULE_SYNTAX.to_string())?;
            if level <= 0 {
                continue; // Ignore. It's harmless but no point in paying the overhead.
            }
            let pat = pat.strip_suffix(".go").map(|p| format!("{p}.rs")).unwrap_or_else(|| pat.to_string());
            let mut toks = Vec::new();
            for comp in pat.split('/') {
                if comp == "*" {
                    toks.push(Tok::OptAny);
                } else if !comp.is_empty() {
                    toks.push(Tok::Lit(format!("/{comp}")));
                }
            }
            if !pat.ends_with(".rs") {
                toks.push(Tok::FileTail);
            }
            filter.push(Pattern { toks, level: Lvl::from_u32(level.min(5) as u32).unwrap_or(Lvl::Trace) });
            // levels above trace behave like trace for comparisons
        }
        // Swap out the vmodule pattern for the new filter system
        let mut g = self.inner.write().unwrap();
        self.override_.store(filter.len() as u32, Ordering::SeqCst);
        g.patterns = filter;
        g.site_cache = HashMap::new();
        Ok(())
    }

    /// Go `BacktraceAt`: when set to a file and line number holding a logging statement, a
    /// stack trace is written to the Info log whenever execution hits that statement. The
    /// file must end in `.go` or `.rs` and is matched against the base file name.
    pub fn backtrace_at(&self, location: &str) -> Result<(), String> {
        let parts: Vec<&str> = location.split(':').collect();
        if parts.len() != 2 {
            return Err(ERR_TRACE_SYNTAX.into());
        }
        let (file, line) = (parts[0].trim(), parts[1].trim());
        if file.is_empty() || line.is_empty() {
            return Err(ERR_TRACE_SYNTAX.into());
        }
        if !file.ends_with(".go") && !file.ends_with(".rs") {
            return Err(ERR_TRACE_SYNTAX.into());
        }
        if line.parse::<i64>().is_err() {
            return Err(ERR_TRACE_SYNTAX.into());
        }
        let mut g = self.inner.write().unwrap();
        g.location = location.to_string();
        self.backtrace.store(location.len() as u32, Ordering::SeqCst);
        Ok(())
    }
}

impl Handler for GlogHandler {
    fn enabled(&self, lvl: Lvl) -> bool {
        // A configured vmodule/backtrace may raise a call site's level; only claim a level is
        // filtered when neither is active.
        if self.override_.load(Ordering::SeqCst) != 0 || self.backtrace.load(Ordering::SeqCst) != 0 {
            return true;
        }
        self.level.load(Ordering::SeqCst) >= lvl as u32
    }

    fn log(&self, r: &mut Record) -> Result<(), HandlerError> {
        // If backtracing is requested, check whether this is the callsite
        if self.backtrace.load(Ordering::SeqCst) > 0 {
            let matched = {
                let g = self.inner.read().unwrap();
                let want = g.location.replace(".go:", ".rs:");
                want == r.call.string()
            };
            if matched {
                // Callsite matched, raise the log level to info and gather the stacks
                r.lvl = Lvl::Info;
                r.msg.push_str("\n\n");
                r.msg.push_str(&std::backtrace::Backtrace::force_capture().to_string());
            }
        }
        // If the global log level allows, fast track logging
        if self.level.load(Ordering::SeqCst) >= r.lvl as u32 {
            return self.origin.read().unwrap().clone().log(r);
        }
        // If no local overrides are present, fast track skipping
        if self.override_.load(Ordering::SeqCst) == 0 {
            return Ok(());
        }
        // Check callsite cache for previously calculated log levels
        let key = (r.call.file, r.call.line);
        let cached = self.inner.read().unwrap().site_cache.get(&key).copied();
        let lvl = match cached {
            Some(l) => l,
            None => {
                let mut g = self.inner.write().unwrap();
                let path = r.call.plus_s();
                let mut lvl = 0u32;
                if let Some(rule) = g.patterns.iter().find(|p| p.matches(&path)) {
                    lvl = rule.level as u32;
                }
                g.site_cache.insert(key, lvl);
                lvl
            }
        };
        if lvl >= r.lvl as u32 {
            return self.origin.read().unwrap().clone().log(r);
        }
        Ok(())
    }
}
