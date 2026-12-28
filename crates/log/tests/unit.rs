//! Ports of `log/format_test.go` plus tests of the handlers, the logger and the glog handler.

use quorum_log::*;
use std::io::Write;
use std::sync::{Arc, Mutex};

struct Buf(Arc<Mutex<Vec<u8>>>);
impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn buf() -> (Arc<Mutex<Vec<u8>>>, Buf) {
    let b = Arc::new(Mutex::new(Vec::new()));
    (b.clone(), Buf(b))
}

fn text(b: &Arc<Mutex<Vec<u8>>>) -> String {
    String::from_utf8(b.lock().unwrap().clone()).unwrap()
}

/// logfmt/terminal output pads values to the widest value seen for the key (process-global
/// state, like Go): compare with runs of spaces collapsed.
fn squash(s: &str) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for c in s.chars() {
        if c == ' ' {
            if !prev_space {
                out.push(c);
            }
            prev_space = true;
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    out
}

/// The root logger is process-global: tests that install a root handler run one at a time.
static ROOT_LOCK: Mutex<()> = Mutex::new(());

/// Go `TestPrettyInt64`.
#[test]
fn pretty_int64() {
    let tests: &[(i64, &str)] = &[
        (0, "0"),
        (10, "10"),
        (-10, "-10"),
        (100, "100"),
        (-100, "-100"),
        (1000, "1000"),
        (-1000, "-1000"),
        (10000, "10000"),
        (-10000, "-10000"),
        (99999, "99999"),
        (-99999, "-99999"),
        (100000, "100,000"),
        (-100000, "-100,000"),
        (1000000, "1,000,000"),
        (-1000000, "-1,000,000"),
        (i64::MAX, "9,223,372,036,854,775,807"),
        (i64::MIN, "-9,223,372,036,854,775,808"),
    ];
    for (i, (n, s)) in tests.iter().enumerate() {
        assert_eq!(format_logfmt_int64(*n), *s, "test {i}");
    }
}

/// Go `TestPrettyUint64`.
#[test]
fn pretty_uint64() {
    let tests: &[(u64, &str)] = &[
        (0, "0"),
        (10, "10"),
        (100, "100"),
        (1000, "1000"),
        (10000, "10000"),
        (99999, "99999"),
        (100000, "100,000"),
        (1000000, "1,000,000"),
        (u64::MAX, "18,446,744,073,709,551,615"),
    ];
    for (i, (n, s)) in tests.iter().enumerate() {
        assert_eq!(format_logfmt_uint64(*n), *s, "test {i}");
    }
}

/// Go `TestPrettyBigInt` (`formatLogfmtBigInt`).
#[test]
fn pretty_big_int() {
    let tests = [
        ("111222333444555678999", "111,222,333,444,555,678,999"),
        ("-111222333444555678999", "-111,222,333,444,555,678,999"),
        ("11122233344455567899900", "11,122,233,344,455,567,899,900"),
        ("-11122233344455567899900", "-11,122,233,344,455,567,899,900"),
    ];
    for (int, s) in tests {
        assert_eq!(format_logfmt_big_int(int), s, "invalid output for {int}");
    }
}

#[test]
fn lvl_names() {
    let all = [Lvl::Crit, Lvl::Error, Lvl::Warn, Lvl::Info, Lvl::Debug, Lvl::Trace];
    let aligned = ["CRIT ", "ERROR", "WARN ", "INFO ", "DEBUG", "TRACE"];
    let short = ["crit", "eror", "warn", "info", "dbug", "trce"];
    for (i, l) in all.iter().enumerate() {
        assert_eq!(l.aligned_string(), aligned[i]);
        assert_eq!(l.to_string(), short[i]);
        assert_eq!(Lvl::from_string(short[i]), Ok(*l));
    }
    assert_eq!(Lvl::from_string("trace"), Ok(Lvl::Trace));
    assert_eq!(Lvl::from_string("error"), Ok(Lvl::Error));
    assert_eq!(Lvl::from_string("nope"), Err("unknown level: nope".to_string()));
}

#[test]
fn odd_context_is_normalized_like_go() {
    let (out, w) = buf();
    let l = new(vec![]);
    l.set_handler(stream_handler(w, logfmt_format()));
    l.info("odd", vec![Value::Str("only-key".into())]);
    let s = squash(&text(&out));
    assert!(s.ends_with("msg=odd only-key=nil LOG15_ERROR=\"Normalized odd number of arguments by adding nil\"\n"), "{s:?}");
}

#[test]
fn child_loggers_share_the_parent_handler_until_overridden() {
    let parent = new(vec![Value::Str("pkg".into()), Value::Str("p".into())]);
    let (out, w) = buf();
    parent.set_handler(stream_handler(w, logfmt_format()));
    let child = parent.new(vec![Value::Str("sub".into()), Value::Str("c".into())]);
    child.info("one", vec![Value::Str("k".into()), Value::Int(1)]);
    assert!(squash(&text(&out)).contains("msg=one pkg=p sub=c k=1\n"), "{:?}", text(&out));
    // replacing the parent's handler is seen by the child
    let (out2, w2) = buf();
    parent.set_handler(stream_handler(w2, logfmt_format()));
    child.info("two", vec![]);
    assert!(squash(&text(&out2)).contains("msg=two pkg=p sub=c"));
    // a child with its own handler no longer follows
    let (out3, w3) = buf();
    child.set_handler(stream_handler(w3, logfmt_format()));
    let (out4, w4) = buf();
    parent.set_handler(stream_handler(w4, logfmt_format()));
    child.info("three", vec![]);
    assert!(text(&out3).contains("msg=three"));
    assert!(text(&out4).is_empty());
}

#[test]
fn handlers() {
    let _g = ROOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // LvlFilterHandler
    let (out, w) = buf();
    let l = new(vec![]);
    l.set_handler(lvl_filter_handler(Lvl::Warn, stream_handler(w, logfmt_format())));
    l.error("e", vec![]);
    l.warn("w", vec![]);
    l.info("i", vec![]);
    l.debug("d", vec![]);
    let s = text(&out);
    assert!(s.contains("msg=e") && s.contains("msg=w") && !s.contains("msg=i") && !s.contains("msg=d"));

    // MatchFilterHandler on context keys and on the level
    let (out, w) = buf();
    let l = new(vec![]);
    l.set_handler(match_filter_handler("pkg", Value::Str("ui".into()), stream_handler(w, logfmt_format())));
    l.info("a", vec![Value::Str("pkg".into()), Value::Str("ui".into())]);
    l.info("b", vec![Value::Str("pkg".into()), Value::Str("db".into())]);
    l.info("c", vec![]);
    let s = text(&out);
    assert!(s.contains("msg=a") && !s.contains("msg=b") && !s.contains("msg=c"));
    let (out, w) = buf();
    l.set_handler(match_filter_handler("lvl", Value::Lvl(Lvl::Error), stream_handler(w, logfmt_format())));
    l.error("x", vec![]);
    l.info("y", vec![]);
    let s = text(&out);
    assert!(s.contains("msg=x") && !s.contains("msg=y"));

    // MultiHandler writes to all, FailoverHandler adds failover_err context
    let (o1, w1) = buf();
    let (o2, w2) = buf();
    l.set_handler(multi_handler(vec![stream_handler(w1, logfmt_format()), stream_handler(w2, terminal_format(false))]));
    l.info("m", vec![]);
    assert!(text(&o1).contains("msg=m") && text(&o2).contains("INFO ["));
    let failing = func_handler(|_| Err(HandlerError("disk full".into())));
    let (o3, w3) = buf();
    l.set_handler(failover_handler(vec![failing.clone(), failing, stream_handler(w3, logfmt_format())]));
    l.info("f", vec![]);
    assert!(squash(&text(&o3)).contains("failover_err_0=\"disk full\" failover_err_1=\"disk full\""), "{:?}", text(&o3));

    // LazyHandler evaluates lazies; the caller handlers add context
    let (o4, w4) = buf();
    l.set_handler(caller_file_handler(stream_handler(w4, logfmt_format())));
    l.info("lazy", vec![Value::Str("v".into()), Value::lazy(|| Value::Int(42))]);
    let s = text(&o4);
    assert!(squash(&s).contains("v=42 caller=unit.rs:"), "{s:?}");
    let (o5, w5) = buf();
    l.set_handler(caller_func_handler(stream_handler(w5, logfmt_format())));
    info!("fn", "k" => 1);
    root().set_handler(discard_handler());
    l.info("noop", vec![]);
    let _ = o5;

    // DiscardHandler
    l.set_handler(discard_handler());
    l.info("nothing", vec![]);
}

#[test]
fn macros_use_the_root_logger_and_capture_the_call_site() {
    let _g = ROOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (out, w) = buf();
    root().set_handler(caller_func_handler(caller_file_handler(stream_handler(w, logfmt_format()))));
    info!("hello", "answer" => 42u64, "name" => "x y", "opt" => None::<u32>, "dur" => std::time::Duration::from_millis(1500));
    warn!("no ctx");
    root().set_handler(discard_handler());
    let s = text(&out);
    let lines: Vec<&str> = s.lines().collect();
    assert_eq!(lines.len(), 2);
    let l0 = squash(lines[0]);
    assert!(l0.contains("lvl=info msg=hello answer=42 name=\"x y\" opt=nil dur=1.5s fn=unit::macros_use_the_root_logger_and_capture_the_call_site caller=unit.rs:"), "{}", lines[0]);
    assert!(squash(lines[1]).contains("lvl=warn msg=\"no ctx\""), "{}", lines[1]);
}

#[test]
fn facade_bridge_routes_log_crate_records_through_the_root_handler() {
    let _g = ROOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (out, w) = buf();
    root().set_handler(stream_handler(w, logfmt_format()));
    assert!(init_facade_bridge());
    // The bridge is process-global: installing it again (another caller, another test in the
    // same binary) must succeed and keep the same logger instead of failing.
    assert!(init_facade_bridge(), "init_facade_bridge must be idempotent once the bridge is installed");
    log_facade_info("from a dependency");
    root().set_handler(discard_handler());
    let s = text(&out);
    assert!(squash(&s).contains("lvl=info msg=\"from a dependency\""), "{s:?}");
}

fn log_facade_info(m: &str) {
    // The `log` crate is only a dev-time facade here: emit through its macro via a tiny shim.
    quorum_log_facade_shim::emit(m);
}

mod quorum_log_facade_shim {
    pub fn emit(m: &str) {
        ::log_facade::info!("{}", m);
    }
    pub fn emit_debug(m: &str) {
        ::log_facade::debug!("{}", m);
    }
}

/// `--vmodule` must raise high-level records even when the global verbosity is Info and the
/// record goes through the `log` facade (the optimization had set the facade max level from
/// the global verbosity alone, dropping vmodule-matched Debug/Trace before the GlogHandler).
#[test]
fn vmodule_raises_log_facade_high_levels() {
    let _g = ROOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (out, w) = buf();
    let g = GlogHandler::new(stream_handler(w, logfmt_format()));
    g.verbosity(Lvl::Info);
    g.vmodule("unit.rs=5").unwrap();
    root().set_handler(g);
    let _ = init_facade_bridge();
    set_facade_verbosity_with_vmodule(3, Some("unit.rs=5"));
    quorum_log_facade_shim::emit_debug("high level from a vmodule-matched file");
    root().set_handler(discard_handler());
    set_facade_verbosity(3);
    let s = squash(&text(&out));
    assert!(s.contains("lvl=dbug msg=\"high level from a vmodule-matched file\""), "vmodule did not raise the log facade level: {s:?}");
}

#[test]
fn checkpoints() {
    let _g = ROOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (out, w) = buf();
    root().set_handler(stream_handler(w, logfmt_format()));
    emit_checkpoint(TX_CREATED, vec![Value::Str("tx".into()), Value::Str("0x1".into())]);
    assert!(text(&out).is_empty(), "disabled by default");
    DO_EMIT_CHECKPOINTS.store(true, std::sync::atomic::Ordering::SeqCst);
    emit_checkpoint(TX_CREATED, vec![Value::Str("tx".into()), Value::Str("0x1".into())]);
    DO_EMIT_CHECKPOINTS.store(false, std::sync::atomic::Ordering::SeqCst);
    root().set_handler(discard_handler());
    assert!(squash(&text(&out)).contains("msg=QUORUM-CHECKPOINT name=TX-CREATED tx=0x1\n"), "{:?}", text(&out));
}

fn rec(file: &'static str, line: u32, lvl: Lvl) -> Record {
    Record {
        time: Time::from_unix(1700000000, 0),
        lvl,
        msg: "m".into(),
        ctx: vec![],
        call: Call { file, line, func: "f" },
        key_names: RecordKeyNames { time: "t", msg: "msg", lvl: "lvl", ctx: "ctx" },
    }
}

#[test]
fn glog_verbosity_vmodule_and_backtrace() {
    let (out, w) = buf();
    let g = GlogHandler::new(stream_handler(w, logfmt_format()));
    g.verbosity(Lvl::Info);
    g.log(&mut rec("crates/p2p/src/server.rs", 1, Lvl::Info)).unwrap();
    g.log(&mut rec("crates/p2p/src/server.rs", 2, Lvl::Debug)).unwrap();
    assert_eq!(text(&out).lines().count(), 1);

    // vmodule raises the level for matching files only
    g.vmodule("p2p/*=5").unwrap();
    g.log(&mut rec("crates/p2p/src/server.rs", 3, Lvl::Trace)).unwrap();
    g.log(&mut rec("crates/eth/src/handler.rs", 4, Lvl::Trace)).unwrap();
    g.log(&mut rec("crates/eth/src/handler.rs", 5, Lvl::Info)).unwrap();
    assert_eq!(text(&out).lines().count(), 3, "{}", text(&out));
    g.vmodule("server.go=4").unwrap();
    g.log(&mut rec("crates/p2p/src/server.rs", 6, Lvl::Debug)).unwrap();
    g.log(&mut rec("crates/p2p/src/dial.rs", 7, Lvl::Debug)).unwrap();
    assert_eq!(text(&out).lines().count(), 4, "{}", text(&out));

    // syntax errors, like Go
    assert_eq!(g.vmodule("nolevel"), Err("expect comma-separated list of filename=N".to_string()));
    assert_eq!(g.vmodule("a=b"), Err("expect comma-separated list of filename=N".to_string()));
    assert_eq!(g.vmodule("=3"), Err("expect comma-separated list of filename=N".to_string()));
    assert!(g.vmodule("a=0,,").is_ok());
    assert_eq!(g.backtrace_at("nofile"), Err("expect file.go:234".to_string()));
    assert_eq!(g.backtrace_at("x.txt:3"), Err("expect file.go:234".to_string()));
    assert_eq!(g.backtrace_at("x.go:y"), Err("expect file.go:234".to_string()));

    // backtrace_at raises to info and appends a stack
    g.verbosity(Lvl::Info);
    g.backtrace_at("server.go:9").unwrap();
    g.log(&mut rec("crates/p2p/src/server.rs", 9, Lvl::Trace)).unwrap();
    let s = text(&out);
    assert!(s.lines().last().unwrap().contains("lvl=info"), "{s}");
    assert!(s.contains("stack backtrace") || s.contains("0:"), "{s}");
    assert!(s.contains("msg=\"m\\n\\n"), "{s}");
}

/// The vmodule patterns are compiled by hand; compare against Go's regexp for a grid of
/// patterns and paths (oracle `vmodgo`).
#[test]
fn vmodule_patterns_agree_with_go_regexp() {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED vmodule_patterns_agree_with_go_regexp: QUORUM_NO_GO_ORACLE=1 (Go oracle not run)");
        return;
    }
    let patterns = [
        "p2p", "p2p/*", "p2p/", "*", "eth/handler.go", "handler.go", "eth/*/handler.go", "*/server.go", "a/b/c", "a/*/c", "p2p/discover/*", "server", "x.go", "*/*", "eth/protocols/*",
    ];
    let paths = [
        "quorum/p2p/server.go",
        "quorum/p2p/discover/table.go",
        "quorum/p2p/discover/v5wire/encoding.go",
        "quorum/eth/handler.go",
        "quorum/eth/protocols/eth/handler.go",
        "quorum/eth/x/handler.go",
        "quorum/a/b/c/d.go",
        "quorum/a/b/c.go",
        "quorum/a/x/y/c/z.go",
        "quorum/server/server.go",
        "quorum/x.go",
        "quorum/p2p.go",
        "quorum/p2px/server.go",
        "quorum/xp2p/server.go",
    ];
    let mut cases = Vec::new();
    for p in patterns {
        for path in paths {
            cases.push(serde_json::json!({"pattern": p, "path": path}));
        }
    }
    let oracle = std::env::var("QUORUM_VMODGO").unwrap_or_else(|_| "/Users/henry/source/quorum-rs-toolchain/gobin/vmodgo".to_string());
    let mut child = std::process::Command::new(&oracle)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("cannot run the Go oracle {oracle}: {e}"));
    child.stdin.take().unwrap().write_all(serde_json::to_string(&cases).unwrap().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    let go: Vec<bool> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(go.len(), cases.len());
    let mut matched = 0;
    for (c, g) in cases.iter().zip(go) {
        let pat = c["pattern"].as_str().unwrap();
        let path = c["path"].as_str().unwrap().replace(".go", ".rs");
        let mine = __vmodule_matches(pat, &path);
        assert_eq!(mine, g, "pattern {pat:?} path {path:?}");
        matched += g as usize;
    }
    assert!(matched > 10, "the grid must contain matching cases ({matched})");
}

/// `%+v` of floats inside a slice: Go switches to the exponent form at 1e6 (not 1e21), as
/// `fmt.Sprintf("%+v", []interface{}{1234567.0, 1e20, 1e21, 0.00001, float32(1234567), float32(3e7)})`
/// printed under the Go 1.20 oracle: `[1.234567e+06 1e+20 1e+21 1e-05 1.234567e+06 3e+07]`.
#[test]
fn floats_inside_lists_use_go_percent_v_exponent_rule() {
    let v = Value::List(vec![Value::F64(1234567.0), Value::F64(1e20), Value::F64(1e21), Value::F64(0.00001), Value::F32(1234567.0), Value::F32(3e7)]);
    let s = quorum_log::format_logfmt_value(&v, false);
    assert_eq!(s.trim_matches('"'), "[1.234567e+06 1e+20 1e+21 1e-05 1.234567e+06 3e+07]");
    let v = Value::List(vec![Value::F64(100000.0), Value::F64(0.0001), Value::F64(123456.5), Value::F64(-0.0)]);
    assert_eq!(quorum_log::format_logfmt_value(&v, false).trim_matches('"'), "[100000 0.0001 123456.5 -0]");
}
