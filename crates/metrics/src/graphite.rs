//! Port of `metrics/graphite.go` and `metrics/opentsdb.go`: plaintext exporters.

use crate::gofmt::{fmt_f, format_f_shortest};
use crate::registry::{Metric, Registry};
use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

/// Go `GraphiteConfig`.
pub struct GraphiteConfig {
    pub addr: SocketAddr,
    pub registry: Arc<dyn Registry>,
    pub flush_interval: Duration,
    pub duration_unit: Duration,
    pub prefix: String,
    pub percentiles: Vec<f64>,
}

/// Go `Graphite`'s default configuration.
pub fn graphite_default_config(r: Arc<dyn Registry>, d: Duration, prefix: &str, addr: SocketAddr) -> GraphiteConfig {
    GraphiteConfig { addr, registry: r, flush_interval: d, duration_unit: Duration::from_nanos(1), prefix: prefix.to_string(), percentiles: vec![0.5, 0.75, 0.95, 0.99, 0.999] }
}

/// The lines Go's `graphite` writes for `reg`, with `now` as the unix timestamp.
pub fn graphite_write(w: &mut dyn Write, reg: &dyn Registry, prefix: &str, du: Duration, percentiles: &[f64], now: i64) -> std::io::Result<()> {
    let du_f = du.as_nanos() as f64;
    let du_i = du.as_nanos() as i64;
    let mut metrics: Vec<(String, Metric)> = Vec::new();
    reg.each(&mut |n, m| metrics.push((n.to_string(), m.clone())));
    for (name, m) in metrics {
        match m {
            Metric::Counter(c) => writeln!(w, "{prefix}.{name}.count {} {now}", c.count())?,
            Metric::Gauge(g) => writeln!(w, "{prefix}.{name}.value {} {now}", g.value())?,
            Metric::GaugeFloat64(g) => writeln!(w, "{prefix}.{name}.value {} {now}", fmt_f(g.value(), 6))?,
            Metric::Histogram(h) => {
                let h = h.snapshot();
                let ps = h.percentiles(percentiles);
                writeln!(w, "{prefix}.{name}.count {} {now}", h.count())?;
                writeln!(w, "{prefix}.{name}.min {} {now}", h.min())?;
                writeln!(w, "{prefix}.{name}.max {} {now}", h.max())?;
                writeln!(w, "{prefix}.{name}.mean {} {now}", fmt_f(h.mean(), 2))?;
                writeln!(w, "{prefix}.{name}.std-dev {} {now}", fmt_f(h.std_dev(), 2))?;
                for (i, k) in percentiles.iter().enumerate() {
                    let key = format_f_shortest(k * 100.0).replacen('.', "", 1);
                    writeln!(w, "{prefix}.{name}.{key}-percentile {} {now}", fmt_f(ps[i], 2))?;
                }
            }
            Metric::Meter(m) => {
                let m = m.snapshot();
                writeln!(w, "{prefix}.{name}.count {} {now}", m.count())?;
                writeln!(w, "{prefix}.{name}.one-minute {} {now}", fmt_f(m.rate1(), 2))?;
                writeln!(w, "{prefix}.{name}.five-minute {} {now}", fmt_f(m.rate5(), 2))?;
                writeln!(w, "{prefix}.{name}.fifteen-minute {} {now}", fmt_f(m.rate15(), 2))?;
                writeln!(w, "{prefix}.{name}.mean {} {now}", fmt_f(m.rate_mean(), 2))?;
            }
            Metric::Timer(t) => {
                let t = t.snapshot();
                let ps = t.percentiles(percentiles);
                writeln!(w, "{prefix}.{name}.count {} {now}", t.count())?;
                writeln!(w, "{prefix}.{name}.min {} {now}", t.min() / du_i)?;
                writeln!(w, "{prefix}.{name}.max {} {now}", t.max() / du_i)?;
                writeln!(w, "{prefix}.{name}.mean {} {now}", fmt_f(t.mean() / du_f, 2))?;
                writeln!(w, "{prefix}.{name}.std-dev {} {now}", fmt_f(t.std_dev() / du_f, 2))?;
                for (i, k) in percentiles.iter().enumerate() {
                    let key = format_f_shortest(k * 100.0).replacen('.', "", 1);
                    writeln!(w, "{prefix}.{name}.{key}-percentile {} {now}", fmt_f(ps[i], 2))?;
                }
                writeln!(w, "{prefix}.{name}.one-minute {} {now}", fmt_f(t.rate1(), 2))?;
                writeln!(w, "{prefix}.{name}.five-minute {} {now}", fmt_f(t.rate5(), 2))?;
                writeln!(w, "{prefix}.{name}.fifteen-minute {} {now}", fmt_f(t.rate15(), 2))?;
                writeln!(w, "{prefix}.{name}.mean-rate {} {now}", fmt_f(t.rate_mean(), 2))?;
            }
            Metric::Healthcheck(_) | Metric::ResettingTimer(_) => {}
        }
    }
    Ok(())
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn graphite(c: &GraphiteConfig) -> Result<(), String> {
    let now = unix_now();
    let mut conn = TcpStream::connect(c.addr).map_err(|e| e.to_string())?;
    graphite_write(&mut conn, &*c.registry, &c.prefix, c.duration_unit, &c.percentiles, now).map_err(|e| e.to_string())
}

/// Go `GraphiteOnce` (prints Go's deprecation warning to the stderr logger like `log.Printf`).
pub fn graphite_once(c: &GraphiteConfig) -> Result<(), String> {
    eprintln!("WARNING: This go-metrics client has been DEPRECATED! It has been moved to https://github.com/cyberdelia/go-metrics-graphite and will be removed from rcrowley/go-metrics on August 12th 2015");
    graphite(c)
}

/// Go `GraphiteWithConfig`: flushes every `flush_interval` forever.
pub fn graphite_with_config(c: GraphiteConfig) {
    eprintln!("WARNING: This go-metrics client has been DEPRECATED! It has been moved to https://github.com/cyberdelia/go-metrics-graphite and will be removed from rcrowley/go-metrics on August 12th 2015");
    loop {
        std::thread::sleep(c.flush_interval);
        if let Err(e) = graphite(&c) {
            eprintln!("{e}");
        }
    }
}

/// Go `OpenTSDBConfig`.
pub struct OpenTsdbConfig {
    pub addr: SocketAddr,
    pub registry: Arc<dyn Registry>,
    pub flush_interval: Duration,
    pub duration_unit: Duration,
    pub prefix: String,
}

/// Go `getShortHostname`.
pub fn get_short_hostname() -> String {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return String::new();
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let host = String::from_utf8_lossy(&buf[..end]).to_string();
    match host.find('.') {
        Some(i) if i > 0 => host[..i].to_string(),
        _ => host,
    }
}

/// The lines Go's `openTSDB` writes for `reg`.
pub fn opentsdb_write(w: &mut dyn Write, reg: &dyn Registry, prefix: &str, du: Duration, host: &str, now: i64) -> std::io::Result<()> {
    let du_f = du.as_nanos() as f64;
    let du_i = du.as_nanos() as i64;
    let mut metrics: Vec<(String, Metric)> = Vec::new();
    reg.each(&mut |n, m| metrics.push((n.to_string(), m.clone())));
    for (name, m) in metrics {
        let mut put = |suffix: &str, val: String| writeln!(w, "put {prefix}.{name}.{suffix} {now} {val} host={host}");
        match m {
            Metric::Counter(c) => put("count", c.count().to_string())?,
            Metric::Gauge(g) => put("value", g.value().to_string())?,
            Metric::GaugeFloat64(g) => put("value", fmt_f(g.value(), 6))?,
            Metric::Histogram(h) => {
                let h = h.snapshot();
                let ps = h.percentiles(&[0.5, 0.75, 0.95, 0.99, 0.999]);
                put("count", h.count().to_string())?;
                put("min", h.min().to_string())?;
                put("max", h.max().to_string())?;
                put("mean", fmt_f(h.mean(), 2))?;
                put("std-dev", fmt_f(h.std_dev(), 2))?;
                put("50-percentile", fmt_f(ps[0], 2))?;
                put("75-percentile", fmt_f(ps[1], 2))?;
                put("95-percentile", fmt_f(ps[2], 2))?;
                put("99-percentile", fmt_f(ps[3], 2))?;
                put("999-percentile", fmt_f(ps[4], 2))?;
            }
            Metric::Meter(m) => {
                let m = m.snapshot();
                put("count", m.count().to_string())?;
                put("one-minute", fmt_f(m.rate1(), 2))?;
                put("five-minute", fmt_f(m.rate5(), 2))?;
                put("fifteen-minute", fmt_f(m.rate15(), 2))?;
                put("mean", fmt_f(m.rate_mean(), 2))?;
            }
            Metric::Timer(t) => {
                let t = t.snapshot();
                let ps = t.percentiles(&[0.5, 0.75, 0.95, 0.99, 0.999]);
                put("count", t.count().to_string())?;
                put("min", (t.min() / du_i).to_string())?;
                put("max", (t.max() / du_i).to_string())?;
                put("mean", fmt_f(t.mean() / du_f, 2))?;
                put("std-dev", fmt_f(t.std_dev() / du_f, 2))?;
                put("50-percentile", fmt_f(ps[0] / du_f, 2))?;
                put("75-percentile", fmt_f(ps[1] / du_f, 2))?;
                put("95-percentile", fmt_f(ps[2] / du_f, 2))?;
                put("99-percentile", fmt_f(ps[3] / du_f, 2))?;
                put("999-percentile", fmt_f(ps[4] / du_f, 2))?;
                put("one-minute", fmt_f(t.rate1(), 2))?;
                put("five-minute", fmt_f(t.rate5(), 2))?;
                put("fifteen-minute", fmt_f(t.rate15(), 2))?;
                put("mean-rate", fmt_f(t.rate_mean(), 2))?;
            }
            Metric::Healthcheck(_) | Metric::ResettingTimer(_) => {}
        }
    }
    Ok(())
}

/// Go `OpenTSDBWithConfig`: flushes every `flush_interval` forever.
pub fn opentsdb_with_config(c: OpenTsdbConfig) {
    loop {
        std::thread::sleep(c.flush_interval);
        let res = TcpStream::connect(c.addr).map_err(|e| e.to_string()).and_then(|mut conn| opentsdb_write(&mut conn, &*c.registry, &c.prefix, c.duration_unit, &get_short_hostname(), unix_now()).map_err(|e| e.to_string()));
        if let Err(e) = res {
            eprintln!("{e}");
        }
    }
}
