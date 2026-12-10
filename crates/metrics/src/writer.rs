//! Port of `metrics/writer.go` and `metrics/log.go`.

use crate::gofmt::{fmt_f, fmt_v_f64, fmt_wd, fmt_wf};
use crate::registry::{Metric, Registry};
use std::io::Write;
use std::time::Duration;

/// `%v` of an `error`: `<nil>` or its text.
fn err_v(e: Option<String>) -> String {
    e.unwrap_or_else(|| "<nil>".to_string())
}

const PS: [f64; 5] = [0.5, 0.75, 0.95, 0.99, 0.999];

/// Renders the lines Go's `WriteOnce` prints for one metric (ResettingTimers have no case).
fn metric_lines(name: &str, m: &Metric, out: &mut Vec<String>) {
    let mut p = |s: String| out.push(s);
    match m {
        Metric::Counter(c) => {
            p(format!("counter {name}\n"));
            p(format!("  count:       {}\n", fmt_wd(c.count(), 9)));
        }
        Metric::Gauge(g) => {
            p(format!("gauge {name}\n"));
            p(format!("  value:       {}\n", fmt_wd(g.value(), 9)));
        }
        Metric::GaugeFloat64(g) => {
            p(format!("gauge {name}\n"));
            p(format!("  value:       {}\n", fmt_f(g.value(), 6)));
        }
        Metric::Healthcheck(h) => {
            h.check();
            p(format!("healthcheck {name}\n"));
            p(format!("  error:       {}\n", err_v(h.error())));
        }
        Metric::Histogram(h) => {
            let h = h.snapshot();
            let ps = h.percentiles(&PS);
            p(format!("histogram {name}\n"));
            p(format!("  count:       {}\n", fmt_wd(h.count(), 9)));
            p(format!("  min:         {}\n", fmt_wd(h.min(), 9)));
            p(format!("  max:         {}\n", fmt_wd(h.max(), 9)));
            p(format!("  mean:        {}\n", fmt_wf(h.mean(), 12, 2)));
            p(format!("  stddev:      {}\n", fmt_wf(h.std_dev(), 12, 2)));
            p(format!("  median:      {}\n", fmt_wf(ps[0], 12, 2)));
            p(format!("  75%:         {}\n", fmt_wf(ps[1], 12, 2)));
            p(format!("  95%:         {}\n", fmt_wf(ps[2], 12, 2)));
            p(format!("  99%:         {}\n", fmt_wf(ps[3], 12, 2)));
            p(format!("  99.9%:       {}\n", fmt_wf(ps[4], 12, 2)));
        }
        Metric::Meter(m) => {
            let m = m.snapshot();
            p(format!("meter {name}\n"));
            p(format!("  count:       {}\n", fmt_wd(m.count(), 9)));
            p(format!("  1-min rate:  {}\n", fmt_wf(m.rate1(), 12, 2)));
            p(format!("  5-min rate:  {}\n", fmt_wf(m.rate5(), 12, 2)));
            p(format!("  15-min rate: {}\n", fmt_wf(m.rate15(), 12, 2)));
            p(format!("  mean rate:   {}\n", fmt_wf(m.rate_mean(), 12, 2)));
        }
        Metric::Timer(t) => {
            let t = t.snapshot();
            let ps = t.percentiles(&PS);
            p(format!("timer {name}\n"));
            p(format!("  count:       {}\n", fmt_wd(t.count(), 9)));
            p(format!("  min:         {}\n", fmt_wd(t.min(), 9)));
            p(format!("  max:         {}\n", fmt_wd(t.max(), 9)));
            p(format!("  mean:        {}\n", fmt_wf(t.mean(), 12, 2)));
            p(format!("  stddev:      {}\n", fmt_wf(t.std_dev(), 12, 2)));
            p(format!("  median:      {}\n", fmt_wf(ps[0], 12, 2)));
            p(format!("  75%:         {}\n", fmt_wf(ps[1], 12, 2)));
            p(format!("  95%:         {}\n", fmt_wf(ps[2], 12, 2)));
            p(format!("  99%:         {}\n", fmt_wf(ps[3], 12, 2)));
            p(format!("  99.9%:       {}\n", fmt_wf(ps[4], 12, 2)));
            p(format!("  1-min rate:  {}\n", fmt_wf(t.rate1(), 12, 2)));
            p(format!("  5-min rate:  {}\n", fmt_wf(t.rate5(), 12, 2)));
            p(format!("  15-min rate: {}\n", fmt_wf(t.rate15(), 12, 2)));
            p(format!("  mean rate:   {}\n", fmt_wf(t.rate_mean(), 12, 2)));
        }
        Metric::ResettingTimer(_) => {}
    }
}

/// Go `WriteOnce`: prints every metric of `r`, sorted by name.
pub fn write_once(r: &dyn Registry, w: &mut dyn Write) {
    let mut named: Vec<(String, Metric)> = Vec::new();
    r.each(&mut |name, m| named.push((name.to_string(), m.clone())));
    named.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, m) in named {
        let mut lines = Vec::new();
        metric_lines(&name, &m, &mut lines);
        for l in lines {
            let _ = w.write_all(l.as_bytes());
        }
    }
}

/// Go `Write`: `WriteOnce` every `d`, forever.
pub fn write(r: &dyn Registry, d: Duration, w: &mut dyn Write) {
    loop {
        std::thread::sleep(d);
        write_once(r, w);
    }
}

/// Go `metrics.Logger`.
pub trait Logger {
    fn printf(&mut self, line: &str);
}

/// Go's `duSuffix := scale.String()[1:]` for a `time.Duration`.
fn duration_suffix(scale: Duration) -> String {
    // Go's Duration.String for the usual scales: "1ns", "1µs", "1ms", "1s", "1m0s", "1h0m0s".
    let s = match scale.as_nanos() {
        1 => "1ns".to_string(),
        1_000 => "1µs".to_string(),
        1_000_000 => "1ms".to_string(),
        n if n % 1_000_000_000 == 0 => {
            let secs = n / 1_000_000_000;
            let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
            if h > 0 {
                format!("{h}h{m}m{s}s")
            } else if m > 0 {
                format!("{m}m{s}s")
            } else {
                format!("{s}s")
            }
        }
        n => format!("{n}ns"),
    };
    s.chars().skip(1).collect()
}

/// One pass of Go's `LogScaled` loop body for every metric.
pub fn log_scaled_once(r: &dyn Registry, scale: Duration, l: &mut dyn Logger) {
    let du = scale.as_nanos() as f64;
    let suffix = duration_suffix(scale);
    let mut metrics: Vec<(String, Metric)> = Vec::new();
    r.each(&mut |name, m| metrics.push((name.to_string(), m.clone())));
    for (name, m) in metrics {
        match &m {
            Metric::Timer(t) => {
                let t = t.snapshot();
                let ps = t.percentiles(&PS);
                l.printf(&format!("timer {name}\n"));
                l.printf(&format!("  count:       {}\n", fmt_wd(t.count(), 9)));
                l.printf(&format!("  min:         {}{suffix}\n", fmt_wf(t.min() as f64 / du, 12, 2)));
                l.printf(&format!("  max:         {}{suffix}\n", fmt_wf(t.max() as f64 / du, 12, 2)));
                l.printf(&format!("  mean:        {}{suffix}\n", fmt_wf(t.mean() / du, 12, 2)));
                l.printf(&format!("  stddev:      {}{suffix}\n", fmt_wf(t.std_dev() / du, 12, 2)));
                l.printf(&format!("  median:      {}{suffix}\n", fmt_wf(ps[0] / du, 12, 2)));
                l.printf(&format!("  75%:         {}{suffix}\n", fmt_wf(ps[1] / du, 12, 2)));
                l.printf(&format!("  95%:         {}{suffix}\n", fmt_wf(ps[2] / du, 12, 2)));
                l.printf(&format!("  99%:         {}{suffix}\n", fmt_wf(ps[3] / du, 12, 2)));
                l.printf(&format!("  99.9%:       {}{suffix}\n", fmt_wf(ps[4] / du, 12, 2)));
                l.printf(&format!("  1-min rate:  {}\n", fmt_wf(t.rate1(), 12, 2)));
                l.printf(&format!("  5-min rate:  {}\n", fmt_wf(t.rate5(), 12, 2)));
                l.printf(&format!("  15-min rate: {}\n", fmt_wf(t.rate15(), 12, 2)));
                l.printf(&format!("  mean rate:   {}\n", fmt_wf(t.rate_mean(), 12, 2)));
            }
            other => {
                let mut lines = Vec::new();
                metric_lines(&name, other, &mut lines);
                for line in lines {
                    l.printf(&line);
                }
            }
        }
    }
}

/// Go `LogScaled`: logs every `freq` forever.
pub fn log_scaled(r: &dyn Registry, freq: Duration, scale: Duration, l: &mut dyn Logger) {
    loop {
        std::thread::sleep(freq);
        log_scaled_once(r, scale, l);
    }
}

/// Go `Log` (nanosecond scale).
pub fn log(r: &dyn Registry, freq: Duration, l: &mut dyn Logger) {
    log_scaled(r, freq, Duration::from_nanos(1), l)
}

#[allow(dead_code)]
fn _unused() -> String {
    fmt_v_f64(0.0)
}
