//! Port of `metrics/exp/exp.go`: the expvar-style JSON handler and the metrics HTTP server.

use crate::gofmt::format_g_shortest;
use crate::registry::{default_registry, Metric, Registry};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex, OnceLock};

/// An expvar variable: `expvar.Int`, `expvar.Float` or a function-backed JSON value.
#[derive(Clone, Debug)]
enum Var {
    Int(i64),
    Float(f64),

}

impl Var {
    fn render(&self) -> String {
        match self {
            Var::Int(i) => i.to_string(),
            Var::Float(f) => format_g_shortest(*f),

        }
    }
}

/// The process-global expvar namespace (Go's `expvar` package registers into one map).
fn vars() -> &'static Mutex<BTreeMap<String, Var>> {
    static V: OnceLock<Mutex<BTreeMap<String, Var>>> = OnceLock::new();
    V.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn cmdline_json() -> String {
    let args: Vec<String> = std::env::args().collect();
    let parts: Vec<String> = args.iter().map(|a| crate::gofmt::json_string(a)).collect();
    format!("[{}]", parts.join(","))
}

/// `expvar`'s built-in `memstats`: Go prints the whole `runtime.MemStats` struct. The Rust
/// process has no Go runtime, so the memory figures come from the OS where one exists and are
/// zero otherwise (documented gap: only the key set is reproduced).
fn memstats_json() -> String {
    let rss = crate::runtime::process_rss_bytes();
    let fields = [
        ("Alloc", rss),
        ("TotalAlloc", rss),
        ("Sys", rss),
        ("Lookups", 0),
        ("Mallocs", 0),
        ("Frees", 0),
        ("HeapAlloc", rss),
        ("HeapSys", rss),
        ("HeapIdle", 0),
        ("HeapInuse", rss),
        ("HeapReleased", 0),
        ("HeapObjects", 0),
        ("StackInuse", 0),
        ("StackSys", 0),
        ("MSpanInuse", 0),
        ("MSpanSys", 0),
        ("MCacheInuse", 0),
        ("MCacheSys", 0),
        ("BuckHashSys", 0),
        ("GCSys", 0),
        ("OtherSys", 0),
        ("NextGC", 0),
        ("LastGC", 0),
        ("PauseTotalNs", 0),
        ("NumGC", 0),
        ("NumForcedGC", 0),
    ];
    let mut s = String::from("{");
    for (i, (k, v)) in fields.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!("\"{k}\":{v}"));
    }
    s.push_str(",\"GCCPUFraction\":0,\"EnableGC\":true,\"DebugGC\":false}");
    s
}

/// Go `expvar.Do`: visits the variables in key order, `cmdline` and `memstats` included.
fn do_vars(f: &mut dyn FnMut(&str, &str)) {
    let mut all: BTreeMap<String, String> = BTreeMap::new();
    all.insert("cmdline".into(), cmdline_json());
    all.insert("memstats".into(), memstats_json());
    for (k, v) in vars().lock().unwrap_or_else(|e| e.into_inner()).iter() {
        all.insert(k.clone(), v.render());
    }
    for (k, v) in all {
        f(&k, &v);
    }
}

/// Test hook: forgets every published variable (Go's expvar namespace is process-global).
#[doc(hidden)]
pub fn __reset_vars() {
    vars().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn set_int(name: &str, v: i64) {
    vars().lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string(), Var::Int(v));
}

fn set_float(name: &str, v: f64) {
    vars().lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string(), Var::Float(v));
}

fn publish(name: &str, m: &Metric) {
    match m {
        Metric::Counter(c) => set_int(name, c.count()),
        Metric::Gauge(g) => set_int(name, g.value()),
        Metric::GaugeFloat64(g) => set_float(name, g.value()),
        Metric::Histogram(h) => {
            let h = h.snapshot();
            let ps = h.percentiles(&[0.5, 0.75, 0.95, 0.99, 0.999]);
            set_int(&format!("{name}.count"), h.count());
            set_float(&format!("{name}.min"), h.min() as f64);
            set_float(&format!("{name}.max"), h.max() as f64);
            set_float(&format!("{name}.mean"), h.mean());
            set_float(&format!("{name}.std-dev"), h.std_dev());
            set_float(&format!("{name}.50-percentile"), ps[0]);
            set_float(&format!("{name}.75-percentile"), ps[1]);
            set_float(&format!("{name}.95-percentile"), ps[2]);
            set_float(&format!("{name}.99-percentile"), ps[3]);
            set_float(&format!("{name}.999-percentile"), ps[4]);
        }
        Metric::Meter(m) => {
            let m = m.snapshot();
            set_int(&format!("{name}.count"), m.count());
            set_float(&format!("{name}.one-minute"), m.rate1());
            set_float(&format!("{name}.five-minute"), m.rate5());
            set_float(&format!("{name}.fifteen-minute"), m.rate15());
            set_float(&format!("{name}.mean"), m.rate_mean());
        }
        Metric::Timer(t) => {
            let t = t.snapshot();
            let ps = t.percentiles(&[0.5, 0.75, 0.95, 0.99, 0.999]);
            set_int(&format!("{name}.count"), t.count());
            set_float(&format!("{name}.min"), t.min() as f64);
            set_float(&format!("{name}.max"), t.max() as f64);
            set_float(&format!("{name}.mean"), t.mean());
            set_float(&format!("{name}.std-dev"), t.std_dev());
            set_float(&format!("{name}.50-percentile"), ps[0]);
            set_float(&format!("{name}.75-percentile"), ps[1]);
            set_float(&format!("{name}.95-percentile"), ps[2]);
            set_float(&format!("{name}.99-percentile"), ps[3]);
            set_float(&format!("{name}.999-percentile"), ps[4]);
            set_float(&format!("{name}.one-minute"), t.rate1());
            set_float(&format!("{name}.five-minute"), t.rate5());
            set_float(&format!("{name}.fifteen-minute"), t.rate15());
            set_float(&format!("{name}.mean-rate"), t.rate_mean());
        }
        Metric::ResettingTimer(t) => {
            let t = t.snapshot();
            let ps = t.percentiles(&[50.0, 75.0, 95.0, 99.0]);
            set_int(&format!("{name}.count"), t.values().len() as i64);
            set_float(&format!("{name}.mean"), t.mean());
            set_int(&format!("{name}.50-percentile"), ps[0]);
            set_int(&format!("{name}.75-percentile"), ps[1]);
            set_int(&format!("{name}.95-percentile"), ps[2]);
            set_int(&format!("{name}.99-percentile"), ps[3]);
        }
        Metric::Healthcheck(_) => panic!("unsupported type for '{name}': *metrics.StandardHealthcheck"),
    }
}

/// Go `(*exp).syncToExpvar`.
pub fn sync_to_expvar(r: &dyn Registry) {
    r.each(&mut |name, m| publish(name, m));
}

/// The body of Go's `expHandler` after syncing `r` into expvar.
pub fn exp_body(r: &dyn Registry) -> String {
    sync_to_expvar(r);
    let mut out = String::from("{\n");
    let mut first = true;
    do_vars(&mut |k, v| {
        if !first {
            out.push_str(",\n");
        }
        first = false;
        out.push_str(&format!("{}: {}", quorum_log::quote(k), v));
    });
    out.push_str("\n}\n");
    out
}

/// A response: status line text, content type and body.
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

/// Routes a request path through the mux Go's `Setup` builds.
pub fn route(path: &str, r: &dyn Registry) -> Response {
    match path {
        "/debug/metrics" => Response { status: 200, content_type: "application/json; charset=utf-8", body: exp_body(r).into_bytes() },
        "/debug/metrics/prometheus" => Response { status: 200, content_type: "text/plain", body: crate::prometheus::render(r).into_bytes() },
        _ => Response { status: 404, content_type: "text/plain; charset=utf-8", body: b"404 page not found\n".to_vec() },
    }
}

fn status_text(code: u16) -> &'static str {
    match code {
        200 => "OK",
        404 => "Not Found",
        400 => "Bad Request",
        _ => "",
    }
}

fn handle(mut stream: TcpStream, reg: Arc<dyn Registry>) {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    // Drain the headers.
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
            break;
        }
    }
    let mut parts = line.split_whitespace();
    let (_method, target) = (parts.next(), parts.next());
    let resp = match target {
        Some(t) => {
            let path = t.split('?').next().unwrap_or(t);
            route(path, &*reg)
        }
        None => Response { status: 400, content_type: "text/plain; charset=utf-8", body: b"400 Bad Request".to_vec() },
    };
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp.status,
        status_text(resp.status),
        resp.content_type,
        resp.body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&resp.body);
}

/// Go `exp.Setup(address)`: serves `/debug/metrics` and `/debug/metrics/prometheus` for the
/// default registry on a background thread. Returns the bound address (useful with port 0).
pub fn setup(address: &str) -> std::io::Result<std::net::SocketAddr> {
    serve(address, default_registry().clone())
}

/// `Setup` for an arbitrary registry.
pub fn serve(address: &str, reg: Arc<dyn Registry>) -> std::io::Result<std::net::SocketAddr> {
    quorum_log::info!("Starting metrics server", "addr" => format!("http://{address}/debug/metrics"));
    let addr = address.to_socket_addrs()?.next().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no address"))?;
    let listener = TcpListener::bind(addr)?;
    let local = listener.local_addr()?;
    std::thread::Builder::new().name("metrics-http".into()).spawn(move || {
        for conn in listener.incoming() {
            match conn {
                Ok(c) => {
                    let reg = reg.clone();
                    std::thread::spawn(move || handle(c, reg));
                }
                Err(e) => {
                    quorum_log::error!("Failure in running metrics server", "err" => e.to_string());
                    return;
                }
            }
        }
    })?;
    Ok(local)
}
