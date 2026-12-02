//! Port of `metrics/prometheus` (collector and handler).

use crate::gofmt::{format_f_shortest, fmt_v_f64};
use crate::registry::{Metric, Registry};

fn mutate_key(key: &str) -> String {
    key.replace('/', "_")
}

/// Go's `%v` of the interface values the collector passes.
pub enum Num {
    I(i64),
    F(f64),
}

impl Num {
    fn v(&self) -> String {
        match self {
            Num::I(i) => i.to_string(),
            Num::F(f) => fmt_v_f64(*f),
        }
    }
}

/// Go's `collector`.
#[derive(Default)]
pub struct Collector {
    buff: String,
}

impl Collector {
    pub fn new() -> Collector {
        Collector::default()
    }

    pub fn into_string(self) -> String {
        self.buff
    }

    fn write_gauge_counter(&mut self, name: &str, value: Num) {
        let name = mutate_key(name);
        self.buff.push_str(&format!("# TYPE {name} gauge\n"));
        self.buff.push_str(&format!("{name} {}\n\n", value.v()));
    }

    fn write_summary_counter(&mut self, name: &str, value: Num) {
        let name = mutate_key(&format!("{name}_count"));
        self.buff.push_str(&format!("# TYPE {name} counter\n"));
        self.buff.push_str(&format!("{name} {}\n\n", value.v()));
    }

    fn write_summary_percentile(&mut self, name: &str, p: &str, value: Num) {
        let name = mutate_key(name);
        self.buff.push_str(&format!("{name} {{quantile=\"{p}\"}} {}\n", value.v()));
    }

    pub fn add_counter(&mut self, name: &str, m: &dyn crate::Counter) {
        self.write_gauge_counter(name, Num::I(m.count()));
    }

    pub fn add_gauge(&mut self, name: &str, m: &dyn crate::Gauge) {
        self.write_gauge_counter(name, Num::I(m.value()));
    }

    pub fn add_gauge_float64(&mut self, name: &str, m: &dyn crate::GaugeFloat64) {
        self.write_gauge_counter(name, Num::F(m.value()));
    }

    pub fn add_histogram(&mut self, name: &str, m: &dyn crate::Histogram) {
        let pv = [0.5, 0.75, 0.95, 0.99, 0.999, 0.9999];
        let ps = m.percentiles(&pv);
        self.write_summary_counter(name, Num::I(m.count()));
        self.buff.push_str(&format!("# TYPE {} summary\n", mutate_key(name)));
        for i in 0..pv.len() {
            self.write_summary_percentile(name, &format_f_shortest(pv[i]), Num::F(ps[i]));
        }
        self.buff.push('\n');
    }

    pub fn add_meter(&mut self, name: &str, m: &dyn crate::Meter) {
        self.write_gauge_counter(name, Num::I(m.count()));
    }

    pub fn add_timer(&mut self, name: &str, m: &dyn crate::Timer) {
        let pv = [0.5, 0.75, 0.95, 0.99, 0.999, 0.9999];
        let ps = m.percentiles(&pv);
        self.write_summary_counter(name, Num::I(m.count()));
        self.buff.push_str(&format!("# TYPE {} summary\n", mutate_key(name)));
        for i in 0..pv.len() {
            self.write_summary_percentile(name, &format_f_shortest(pv[i]), Num::F(ps[i]));
        }
        self.buff.push('\n');
    }

    pub fn add_resetting_timer(&mut self, name: &str, m: &dyn crate::ResettingTimer) {
        if m.values().is_empty() {
            return;
        }
        let ps = m.percentiles(&[50.0, 95.0, 99.0]);
        let val = m.values();
        self.write_summary_counter(name, Num::I(val.len() as i64));
        self.buff.push_str(&format!("# TYPE {} summary\n", mutate_key(name)));
        self.write_summary_percentile(name, "0.50", Num::I(ps[0]));
        self.write_summary_percentile(name, "0.95", Num::I(ps[1]));
        self.write_summary_percentile(name, "0.99", Num::I(ps[2]));
        self.buff.push('\n');
    }
}

/// The body Go's `prometheus.Handler` writes for `reg` (names sorted, snapshots taken).
pub fn render(reg: &dyn Registry) -> String {
    let mut names: Vec<String> = Vec::new();
    reg.each(&mut |name, _| names.push(name.to_string()));
    names.sort();
    let mut c = Collector::new();
    for name in names {
        match reg.get(&name) {
            Some(Metric::Counter(m)) => c.add_counter(&name, &*m.snapshot()),
            Some(Metric::Gauge(m)) => c.add_gauge(&name, &*m.snapshot()),
            Some(Metric::GaugeFloat64(m)) => c.add_gauge_float64(&name, &*m.snapshot()),
            Some(Metric::Histogram(m)) => c.add_histogram(&name, &*m.snapshot()),
            Some(Metric::Meter(m)) => c.add_meter(&name, &*m.snapshot()),
            Some(Metric::Timer(m)) => c.add_timer(&name, &*m.snapshot()),
            Some(Metric::ResettingTimer(m)) => c.add_resetting_timer(&name, &*m.snapshot()),
            Some(Metric::Healthcheck(_)) => {
                // Go's default branch: log.Warn("Unknown Prometheus metric type", "type", "%T")
                quorum_log::warn!("Unknown Prometheus metric type", "type" => "*metrics.StandardHealthcheck");
            }
            None => {}
        }
    }
    c.into_string()
}
