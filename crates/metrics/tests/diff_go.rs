//! Differential test against the Go `metrics` package: the oracle `metricsgo` builds a
//! registry from a deterministic spec and prints what every exporter produces (JSON,
//! WriteOnce, Prometheus, expvar JSON, Graphite, OpenTSDB, InfluxDB request, LogScaled);
//! this test builds the same registry in Rust and compares the outputs byte for byte (after
//! masking timestamps, the host name and the random iteration order of Go's `Registry.Each`).

use quorum_metrics::*;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

const DEFAULT_ORACLE: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/metricsgo";

fn oracle() -> Option<String> {
    if std::env::var("QUORUM_NO_GO_ORACLE").map(|v| v == "1").unwrap_or(false) {
        eprintln!("SKIPPED (QUORUM_NO_GO_ORACLE=1): metrics differential test against Go");
        return None;
    }
    let p = std::env::var("QUORUM_METRICSGO").unwrap_or_else(|_| DEFAULT_ORACLE.to_string());
    assert!(std::path::Path::new(&p).exists(), "Go oracle {p} is missing (set QUORUM_NO_GO_ORACLE=1 to skip knowingly)");
    Some(p)
}

fn run_oracle(bin: &str, spec: &Value) -> Value {
    let mut child = Command::new(bin).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().expect("spawn oracle");
    child.stdin.take().unwrap().write_all(spec.to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "oracle failed");
    serde_json::from_slice(&out.stdout).expect("oracle output")
}

fn i64s(v: &Value, key: &str) -> Vec<i64> {
    v.get(key).and_then(|x| x.as_array()).map(|a| a.iter().map(|n| n.as_i64().unwrap()).collect()).unwrap_or_default()
}

/// Builds `(registry without healthchecks, registry with them)` from a spec.
fn build(spec: &Value) -> (Arc<dyn Registry>, Arc<dyn Registry>) {
    set_enabled(true);
    rand_seed(spec["seed"].as_i64().unwrap_or(0));
    let reg = new_registry();
    let reg_hc = new_registry();
    for it in spec["metrics"].as_array().unwrap() {
        let name = it["name"].as_str().unwrap();
        let m: Metric = match it["type"].as_str().unwrap() {
            "counter" => {
                let c = new_counter();
                for d in i64s(it, "inc") {
                    if d >= 0 {
                        c.inc(d)
                    } else {
                        c.dec(-d)
                    }
                }
                Metric::Counter(c)
            }
            "gauge" => {
                let g = new_gauge();
                g.update(it["ivalue"].as_i64().unwrap_or(0));
                Metric::Gauge(g)
            }
            "gaugef" => {
                let g = new_gauge_float64();
                g.update(match it["special"].as_str().unwrap_or("") {
                    "nan" => f64::NAN,
                    "inf" => f64::INFINITY,
                    "-inf" => f64::NEG_INFINITY,
                    "-0" => -0.0,
                    _ => it["value"].as_f64().unwrap_or(0.0),
                });
                Metric::GaugeFloat64(g)
            }
            t @ ("histogram_uniform" | "histogram_exp") => {
                let size = it["size"].as_u64().unwrap() as usize;
                let s = if t == "histogram_uniform" { UniformSample::new(size) } else { ExpDecaySample::new(size, it["alpha"].as_f64().unwrap()) };
                let h = new_histogram(s);
                for v in i64s(it, "values") {
                    h.update(v);
                }
                Metric::Histogram(h)
            }
            "meter" => {
                let m = new_meter();
                for v in i64s(it, "marks") {
                    m.mark(v);
                }
                Metric::Meter(m)
            }
            "timer" => {
                let t = new_timer();
                for v in i64s(it, "values") {
                    t.update(Duration::from_nanos(v as u64));
                }
                Metric::Timer(t)
            }
            "resetting" => {
                let t = new_resetting_timer();
                for v in i64s(it, "values") {
                    t.update(Duration::from_nanos(v as u64));
                }
                Metric::ResettingTimer(t)
            }
            "health" => {
                let err = it["err"].as_str().unwrap().to_string();
                let hc = new_healthcheck(move |h| {
                    if err.is_empty() {
                        h.healthy()
                    } else {
                        h.unhealthy(err.clone())
                    }
                });
                reg_hc.register(name, Metric::Healthcheck(hc)).unwrap();
                continue;
            }
            t => panic!("unknown type {t}"),
        };
        reg.register(name, m.clone()).unwrap();
        reg_hc.register(name, m).unwrap();
    }
    (reg, reg_hc)
}

fn last_token_masked(line: &str) -> String {
    if line.starts_with('#') {
        return line.to_string();
    }
    match line.rfind(' ') {
        Some(i) => format!("{} T", &line[..i]),
        None => line.to_string(),
    }
}

fn sorted_masked_lines(text: &str, mask: impl Fn(&str) -> String) -> Vec<String> {
    let mut v: Vec<String> = text.lines().map(|l| mask(l)).collect();
    v.sort();
    v
}

fn mask_tsdb(line: &str) -> String {
    // "put NAME NOW VALUE host=H": NAME may contain spaces, so parse from the right.
    let mut it = line.rsplitn(3, ' ');
    let (_host, value, rest) = (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or(""));
    match rest.rsplit_once(' ') {
        Some((head, _now)) => format!("{head} T {value} host=H"),
        None => line.to_string(),
    }
}

struct LineLogger(Vec<String>);

impl Logger for LineLogger {
    fn printf(&mut self, line: &str) {
        self.0.push(line.to_string());
    }
}

/// Runs `influxdb_with_tags_once` against a throwaway HTTP server and returns the request.
fn capture_influx(reg: &dyn Registry, tags: &std::collections::BTreeMap<String, String>) -> Value {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            let n = s.read(&mut tmp).unwrap();
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                let cl: usize = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
                if buf.len() >= pos + 4 + cl {
                    break;
                }
            }
            if n == 0 {
                break;
            }
        }
        s.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").unwrap();
        buf
    });
    influxdb::influxdb_with_tags_once(reg, &format!("http://127.0.0.1:{port}"), "geth", "user", "pw", "ns.", tags).expect("influx send");
    let raw = h.join().unwrap();
    let pos = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..pos]).to_string();
    let body = String::from_utf8_lossy(&raw[pos + 4..]).to_string();
    let first = head.lines().next().unwrap().to_string();
    let mut parts = first.split(' ');
    let method = parts.next().unwrap().to_string();
    let target = parts.next().unwrap().to_string();
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let header = |n: &str| head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix(&format!("{n}:")).map(|_| l.split_once(':').unwrap().1.trim().to_string())).unwrap_or_default();
    json!({"method": method, "path": path, "query": query, "content_type": header("content-type"), "user_agent": header("user-agent"), "auth": header("authorization"), "body": body})
}

fn check_spec(bin: &str, label: &str, spec: Value) {
    // The oracle starts `LogScaled` as a goroutine and snapshots its lines after a fixed
    // 35 ms sleep. Under CPU pressure the goroutine can miss that window and the oracle
    // reports an empty log; a fresh process gives it a new chance. The spec has metrics in
    // every call except "empty", where an empty log is the expected answer.
    let has_metrics = spec["metrics"].as_array().map_or(false, |a| !a.is_empty());
    let mut go = run_oracle(bin, &spec);
    for _ in 0..10 {
        if !has_metrics || go.get("log").and_then(|v| v.as_array()).map_or(false, |a| !a.is_empty()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
        go = run_oracle(bin, &spec);
    }
    exp::__reset_vars();
    let (reg, reg_hc) = build(&spec);
    let tags: std::collections::BTreeMap<String, String> = spec["tags"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect()).unwrap_or_default();

    // getall JSON and WriteOnce
    let mut b = Vec::new();
    write_json_once(&*reg_hc, &mut b);
    assert_eq!(String::from_utf8(b).unwrap(), go["getall_json"].as_str().unwrap(), "{label}: getall json");
    let mut b = Vec::new();
    write_once(&*reg_hc, &mut b);
    assert_eq!(String::from_utf8(b).unwrap(), go["write_once"].as_str().unwrap(), "{label}: write_once");

    // Prometheus (also resets resetting timers through Snapshot, as in Go's order).
    let resp = exp::route("/debug/metrics/prometheus", &*reg);
    assert_eq!(String::from_utf8(resp.body).unwrap(), go["prometheus"].as_str().unwrap(), "{label}: prometheus");
    assert_eq!(resp.content_type, go["prometheus_ct"].as_str().unwrap());

    // expvar JSON, metric lines only.
    let resp = exp::route("/debug/metrics", &*reg);
    assert_eq!(resp.content_type, go["exp_ct"].as_str().unwrap());
    let body = String::from_utf8(resp.body).unwrap();
    let keep: Vec<&str> = body.split('\n').filter(|l| !l.starts_with("\"cmdline\"") && !l.starts_with("\"memstats\"")).collect();
    assert_eq!(keep.join("\n"), go["exp"].as_str().unwrap(), "{label}: exp");

    // Graphite / OpenTSDB, order-insensitive.
    let mut g = Vec::new();
    graphite::graphite_write(&mut g, &*reg, "some.prefix", Duration::from_millis(1), &[0.5, 0.75, 0.99, 0.999], 1).unwrap();
    assert_eq!(sorted_masked_lines(&String::from_utf8(g).unwrap(), last_token_masked), sorted_masked_lines(go["graphite"].as_str().unwrap(), last_token_masked), "{label}: graphite");
    let mut t = Vec::new();
    graphite::opentsdb_write(&mut t, &*reg, "ts.prefix", Duration::from_millis(1), "H", 1).unwrap();
    assert_eq!(sorted_masked_lines(&String::from_utf8(t).unwrap(), mask_tsdb), sorted_masked_lines(go["opentsdb"].as_str().unwrap(), mask_tsdb), "{label}: opentsdb");

    // InfluxDB request.
    let rq = capture_influx(&*reg, &tags);
    let grq = &go["influx"];
    for k in ["method", "path", "query", "content_type", "user_agent", "auth"] {
        assert_eq!(rq[k], grq[k], "{label}: influx {k}");
    }
    assert_eq!(sorted_masked_lines(rq["body"].as_str().unwrap(), last_token_masked), sorted_masked_lines(grq["body"].as_str().unwrap(), last_token_masked), "{label}: influx body");

    // LogScaled blocks.
    let mut ll = LineLogger(Vec::new());
    log_scaled_once(&*reg, Duration::from_millis(1), &mut ll);
    let mut blocks: Vec<String> = Vec::new();
    for l in ll.0 {
        if !l.starts_with(' ') {
            blocks.push(l);
        } else {
            blocks.last_mut().unwrap().push_str(&l);
        }
    }
    blocks.sort();
    blocks.dedup();
    let go_blocks: Vec<String> = go["log"].as_array().map(|a| a.iter().map(|x| x.as_str().unwrap().to_string()).collect()).unwrap_or_default();
    assert_eq!(blocks, go_blocks, "{label}: log");
}

fn spec_basic() -> Value {
    json!({"seed":1,"tags":{"host":"local host","a=b":"c,d"},"metrics":[
        {"type":"counter","name":"c/one","inc":[5,-2,100]},
        {"type":"gauge","name":"g1","ivalue":-47},
        {"type":"gaugef","name":"gf","value":34567.89},
        {"type":"histogram_uniform","name":"hu","size":100,"values":[5,1,9,3,7,100,2000]},
        {"type":"histogram_exp","name":"he","size":1028,"alpha":0.015,"values":[10,20,30,40,50,12345678]},
        {"type":"meter","name":"m1","marks":[1,2,3]},
        {"type":"timer","name":"t1","values":[20000000,21000000,22000000,120000000,23000000]},
        {"type":"resetting","name":"r1","values":[10,11,12,120,13,14]},
        {"type":"health","name":"hc_ok","err":""},
        {"type":"health","name":"hc_bad","err":"<boom> & \"q\"\n"}
    ]})
}

fn spec_floats() -> Value {
    json!({"seed":7,"tags":{},"metrics":[
        {"type":"gaugef","name":"f/tiny","value":1e-7},
        {"type":"gaugef","name":"f/small","value":0.000123},
        {"type":"gaugef","name":"f/million","value":1234567.0},
        {"type":"gaugef","name":"f/hundredk","value":100000.0},
        {"type":"gaugef","name":"f/huge","value":1.5e21},
        {"type":"gaugef","name":"f/big20","value":1e20},
        {"type":"gaugef","name":"f/sum","value":0.30000000000000004},
        {"type":"gaugef","name":"f/neg","value":-12345.6789},
        {"type":"gaugef","name":"f/negzero","special":"-0"},
        {"type":"gaugef","name":"f/nan","special":"nan"},
        {"type":"gaugef","name":"f/inf","special":"inf"},
        {"type":"gaugef","name":"f/ninf","special":"-inf"},
        {"type":"counter","name":"c/min","inc":[-i64::MAX]},
        {"type":"gauge","name":"g/max","ivalue":i64::MAX}
    ]})
}

fn spec_hist() -> Value {
    let vals: Vec<i64> = (1..=300).map(|i| (i * i * 37) % 10007 - 500).collect();
    json!({"seed":3,"tags":{"x":"y"},"metrics":[
        {"type":"histogram_uniform","name":"hist uniform","size":1000,"values":vals},
        {"type":"histogram_exp","name":"hist-exp,1","size":1028,"alpha":0.015,"values":vals},
        {"type":"histogram_uniform","name":"hist/empty","size":10,"values":[]},
        {"type":"histogram_uniform","name":"hist/extreme","size":10,"values":[i64::MAX, i64::MIN, 0]},
        {"type":"timer","name":"timer/empty","values":[]},
        {"type":"timer","name":"timer/one","values":[1]},
        {"type":"timer","name":"timer/many","values":vals.iter().map(|v| v.abs() * 1000).collect::<Vec<i64>>()},
        {"type":"resetting","name":"rt/one","values":[5]},
        {"type":"resetting","name":"rt/empty","values":[]},
        {"type":"resetting","name":"rt/many","values":vals.iter().map(|v| v.abs()).collect::<Vec<i64>>()},
        {"type":"meter","name":"meter/zero","marks":[]},
        {"type":"meter","name":"meter/big","marks":[1000000000,2000000000,-5]}
    ]})
}

fn spec_names() -> Value {
    json!({"seed":9,"tags":{"k1":"v1","empty":"","sp ace":"v w","eq=":"a=b,c"},"metrics":[
        {"type":"counter","name":"a/b/c","inc":[1]},
        {"type":"counter","name":"name with space","inc":[2]},
        {"type":"counter","name":"quote\"name","inc":[3]},
        {"type":"counter","name":"uni\u{e9}\u{4e16}\u{754c}","inc":[4]},
        {"type":"counter","name":"lt<gt>amp&","inc":[5]},
        {"type":"gauge","name":"tab\tname","ivalue":6},
        {"type":"health","name":"hc/fail","err":"line1\nline2\t\u{1}"}
    ]})
}

#[test]
fn exporters_match_go() {
    let Some(bin) = oracle() else { return };
    check_spec(&bin, "basic", spec_basic());
    check_spec(&bin, "floats", spec_floats());
    check_spec(&bin, "hist", spec_hist());
    check_spec(&bin, "names", spec_names());
    check_spec(&bin, "empty", json!({"seed":1,"tags":{},"metrics":[]}));
}

fn fmt_g(f: f64) -> String {
    // strconv.FormatFloat(f, 'g', -1, 64) is what the oracle prints; this is its Rust port.
    gofmt::format_g_shortest(f)
}

fn lcg(state: &mut u64) -> u64 {
    *state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    *state >> 33
}

/// Sample statistics, percentile maths, resetting-timer percentiles and EWMA sequences on
/// deterministic pseudo-random inputs.
#[test]
fn calculations_match_go() {
    let Some(bin) = oracle() else { return };
    let mut st = 12345u64;
    let mut calcs = Vec::new();
    let sizes = [0usize, 1, 2, 3, 5, 10, 99, 100, 101, 1000];
    for (i, n) in sizes.iter().enumerate() {
        let values: Vec<i64> = (0..*n).map(|_| match i % 3 {
            0 => lcg(&mut st) as i64 % 1000,
            1 => lcg(&mut st) as i64 - (1 << 30),
            _ => (lcg(&mut st) as i64) << 20,
        }).collect();
        calcs.push(json!({"values": values, "ps": [0.0, 0.01, 0.25, 0.5, 0.75, 0.95, 0.99, 0.999, 1.0, 1.5, -0.1], "rps": [0.0, 5.0, 50.0, 95.0, 99.0, 99.9, 100.0]}));
        calcs.push(json!({"values": values, "ps": [0.5], "rps": [-1.0, -50.0]}));
    }
    let ewma: Vec<Vec<i64>> = (0..6).map(|k| (0..40).map(|_| if k == 0 { 0 } else { (lcg(&mut st) % (1 << (4 * k))) as i64 }).collect()).collect();
    let spec = json!({"seed": 1, "tags": {}, "metrics": [], "calc": calcs, "ewma": ewma});
    let go = run_oracle(&bin, &spec);

    set_enabled(true);
    for (i, c) in spec["calc"].as_array().unwrap().iter().enumerate() {
        let g = &go["calc"][i];
        let vals = i64s(c, "values");
        let ps: Vec<f64> = c["ps"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        let rps: Vec<f64> = c["rps"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        let got: Vec<String> = sample_percentiles(&mut vals.clone(), &ps).into_iter().map(fmt_g).collect();
        assert_eq!(json!(got), g["percentiles"], "calc {i}: percentiles");
        assert_eq!(fmt_g(sample_mean(&vals)), g["mean"].as_str().unwrap(), "calc {i}: mean");
        assert_eq!(fmt_g(sample_variance(&vals)), g["variance"].as_str().unwrap(), "calc {i}: variance");
        assert_eq!(fmt_g(sample_std_dev(&vals)), g["stddev"].as_str().unwrap(), "calc {i}: stddev");
        assert_eq!(json!(sample_min(&vals)), g["min"]);
        assert_eq!(json!(sample_max(&vals)), g["max"]);
        assert_eq!(json!(sample_sum(&vals)), g["sum"]);

        let rt = new_resetting_timer();
        for v in &vals {
            rt.update(Duration::from_nanos(*v as u64));
        }
        let snap = rt.snapshot();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| snap.percentiles(&rps)));
        match res {
            Ok(p) => {
                assert_eq!(g["rt_panic"].as_str().unwrap(), "", "calc {i}: Go panicked but Rust did not");
                assert_eq!(json!(p), g["rt_percentiles"], "calc {i}: resetting percentiles");
            }
            Err(_) => assert_ne!(g["rt_panic"].as_str().unwrap(), "", "calc {i}: Rust panicked but Go did not"),
        }
        assert_eq!(fmt_g(snap.mean()), g["rt_mean"].as_str().unwrap(), "calc {i}: resetting mean");
        assert_eq!(json!(snap.values()), g["rt_values"], "calc {i}: resetting values");
    }

    for (k, ups) in ewma.iter().enumerate() {
        let (a1, a5, a15) = (new_ewma1(), new_ewma5(), new_ewma15());
        let mut rates = Vec::new();
        for u in ups {
            for a in [&a1, &a5, &a15] {
                a.update(*u);
                a.tick();
                rates.push(fmt_g(a.rate()));
            }
        }
        assert_eq!(json!(rates), go["ewma"][k]["rates"], "ewma sequence {k}");
    }
}
