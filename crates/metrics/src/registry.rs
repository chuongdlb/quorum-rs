//! Port of `metrics/registry.go` and `metrics/json.go`.

use crate::counter::Counter;
use crate::gauge::{Gauge, GaugeFloat64};
use crate::gofmt::{json_f64, json_string};
use crate::healthcheck::Healthcheck;
use crate::histogram::Histogram;
use crate::meter::Meter;
use crate::resetting_timer::ResettingTimer;
use crate::timer::Timer;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

/// What Go stores in a registry as `interface{}`: one of the eight metric interfaces.
#[derive(Clone)]
pub enum Metric {
    Counter(Arc<dyn Counter>),
    Gauge(Arc<dyn Gauge>),
    GaugeFloat64(Arc<dyn GaugeFloat64>),
    Healthcheck(Arc<dyn Healthcheck>),
    Histogram(Arc<dyn Histogram>),
    Meter(Arc<dyn Meter>),
    Timer(Arc<dyn Timer>),
    ResettingTimer(Arc<dyn ResettingTimer>),
}

impl Metric {
    /// The Go interface name, for panics that mimic a failed type assertion.
    pub fn type_name(&self) -> &'static str {
        match self {
            Metric::Counter(_) => "metrics.Counter",
            Metric::Gauge(_) => "metrics.Gauge",
            Metric::GaugeFloat64(_) => "metrics.GaugeFloat64",
            Metric::Healthcheck(_) => "metrics.Healthcheck",
            Metric::Histogram(_) => "metrics.Histogram",
            Metric::Meter(_) => "metrics.Meter",
            Metric::Timer(_) => "metrics.Timer",
            Metric::ResettingTimer(_) => "metrics.ResettingTimer",
        }
    }
}

macro_rules! metric_from {
    ($($variant:ident($t:ty)),*) => {$(
        impl From<Arc<$t>> for Metric { fn from(v: Arc<$t>) -> Metric { Metric::$variant(v) } }
    )*};
}
metric_from!(Counter(dyn Counter), Gauge(dyn Gauge), GaugeFloat64(dyn GaugeFloat64), Healthcheck(dyn Healthcheck), Histogram(dyn Histogram), Meter(dyn Meter), Timer(dyn Timer), ResettingTimer(dyn ResettingTimer));

/// Go `DuplicateMetric`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateMetric(pub String);

impl fmt::Display for DuplicateMetric {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "duplicate metric: {}", self.0)
    }
}

impl std::error::Error for DuplicateMetric {}

/// A value in `GetAll`'s `map[string]interface{}`.
#[derive(Clone, Debug, PartialEq)]
pub enum MetricValue {
    Int(i64),
    Float(f64),
    Str(String),
    Nil,
}

/// Go `Registry`: holds references to metrics.
pub trait Registry: Send + Sync {
    /// Calls `f` for each registered metric. Go iterates a map (random order); this port
    /// iterates in name order.
    fn each(&self, f: &mut dyn FnMut(&str, &Metric));
    fn get(&self, name: &str) -> Option<Metric>;
    fn get_all(&self) -> BTreeMap<String, BTreeMap<String, MetricValue>>;
    /// Returns the existing metric or registers the one `make` builds.
    fn get_or_register(&self, name: &str, make: &dyn Fn() -> Metric) -> Metric;
    fn register(&self, name: &str, m: Metric) -> Result<(), DuplicateMetric>;
    fn run_healthchecks(&self);
    fn unregister(&self, name: &str);
    fn unregister_all(&self);
    /// Internal: `Each` restricted to names starting with `prefix` (Go's `findPrefix`).
    #[doc(hidden)]
    fn each_with_prefix(&self, prefix: &str, f: &mut dyn FnMut(&str, &Metric));
    /// Go `MarshalJSON` of the registry (`json.Marshal(r.GetAll())`).
    fn marshal_json(&self) -> Result<String, String> {
        marshal_all(&self.get_all())
    }
}

/// Go `Stoppable`.
pub trait Stoppable {
    fn stop(&self);
}

/// Go `StandardRegistry`.
#[derive(Default)]
pub struct StandardRegistry {
    metrics: Mutex<BTreeMap<String, Metric>>,
}

/// Go `NewRegistry`.
pub fn new_registry() -> Arc<dyn Registry> {
    Arc::new(StandardRegistry::default())
}

fn stop_metric(m: &Metric) {
    match m {
        Metric::Meter(m) => m.stop(),
        Metric::Timer(t) => t.stop(),
        _ => {}
    }
}

impl StandardRegistry {
    fn registered(&self) -> Vec<(String, Metric)> {
        self.metrics.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

impl Registry for StandardRegistry {
    fn each(&self, f: &mut dyn FnMut(&str, &Metric)) {
        for (name, m) in self.registered() {
            f(&name, &m);
        }
    }
    fn each_with_prefix(&self, prefix: &str, f: &mut dyn FnMut(&str, &Metric)) {
        for (name, m) in self.registered() {
            if name.starts_with(prefix) {
                f(&name, &m);
            }
        }
    }
    fn get(&self, name: &str) -> Option<Metric> {
        self.metrics.lock().unwrap_or_else(|e| e.into_inner()).get(name).cloned()
    }
    fn get_or_register(&self, name: &str, make: &dyn Fn() -> Metric) -> Metric {
        let mut g = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = g.get(name) {
            return m.clone();
        }
        let m = make();
        g.insert(name.to_string(), m.clone());
        m
    }
    fn register(&self, name: &str, m: Metric) -> Result<(), DuplicateMetric> {
        let mut g = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        if g.contains_key(name) {
            return Err(DuplicateMetric(name.to_string()));
        }
        g.insert(name.to_string(), m);
        Ok(())
    }
    fn run_healthchecks(&self) {
        let g = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        for m in g.values() {
            if let Metric::Healthcheck(h) = m {
                h.check();
            }
        }
    }
    fn get_all(&self) -> BTreeMap<String, BTreeMap<String, MetricValue>> {
        let mut data = BTreeMap::new();
        self.each(&mut |name, m| {
            let mut values: BTreeMap<String, MetricValue> = BTreeMap::new();
            let mut set = |k: &str, v: MetricValue| {
                values.insert(k.to_string(), v);
            };
            match m {
                Metric::Counter(c) => set("count", MetricValue::Int(c.count())),
                Metric::Gauge(g) => set("value", MetricValue::Int(g.value())),
                Metric::GaugeFloat64(g) => set("value", MetricValue::Float(g.value())),
                Metric::Healthcheck(h) => {
                    set("error", MetricValue::Nil);
                    h.check();
                    if let Some(e) = h.error() {
                        set("error", MetricValue::Str(e));
                    }
                }
                Metric::Histogram(h) => {
                    let h = h.snapshot();
                    let ps = h.percentiles(&[0.5, 0.75, 0.95, 0.99, 0.999]);
                    set("count", MetricValue::Int(h.count()));
                    set("min", MetricValue::Int(h.min()));
                    set("max", MetricValue::Int(h.max()));
                    set("mean", MetricValue::Float(h.mean()));
                    set("stddev", MetricValue::Float(h.std_dev()));
                    set("median", MetricValue::Float(ps[0]));
                    set("75%", MetricValue::Float(ps[1]));
                    set("95%", MetricValue::Float(ps[2]));
                    set("99%", MetricValue::Float(ps[3]));
                    set("99.9%", MetricValue::Float(ps[4]));
                }
                Metric::Meter(m) => {
                    let m = m.snapshot();
                    set("count", MetricValue::Int(m.count()));
                    set("1m.rate", MetricValue::Float(m.rate1()));
                    set("5m.rate", MetricValue::Float(m.rate5()));
                    set("15m.rate", MetricValue::Float(m.rate15()));
                    set("mean.rate", MetricValue::Float(m.rate_mean()));
                }
                Metric::Timer(t) => {
                    let t = t.snapshot();
                    let ps = t.percentiles(&[0.5, 0.75, 0.95, 0.99, 0.999]);
                    set("count", MetricValue::Int(t.count()));
                    set("min", MetricValue::Int(t.min()));
                    set("max", MetricValue::Int(t.max()));
                    set("mean", MetricValue::Float(t.mean()));
                    set("stddev", MetricValue::Float(t.std_dev()));
                    set("median", MetricValue::Float(ps[0]));
                    set("75%", MetricValue::Float(ps[1]));
                    set("95%", MetricValue::Float(ps[2]));
                    set("99%", MetricValue::Float(ps[3]));
                    set("99.9%", MetricValue::Float(ps[4]));
                    set("1m.rate", MetricValue::Float(t.rate1()));
                    set("5m.rate", MetricValue::Float(t.rate5()));
                    set("15m.rate", MetricValue::Float(t.rate15()));
                    set("mean.rate", MetricValue::Float(t.rate_mean()));
                }
                Metric::ResettingTimer(_) => {} // no case in Go: an empty map
            }
            data.insert(name.to_string(), values);
        });
        data
    }
    fn unregister(&self, name: &str) {
        let mut g = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = g.get(name) {
            stop_metric(m);
        }
        g.remove(name);
    }
    fn unregister_all(&self) {
        let mut g = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        for m in g.values() {
            stop_metric(m);
        }
        g.clear();
    }
}

/// Go `PrefixedRegistry`: a registry that prefixes every name it is given.
pub struct PrefixedRegistry {
    underlying: Arc<dyn Registry>,
    prefix: String,
}

/// Go `NewPrefixedRegistry`.
pub fn new_prefixed_registry(prefix: &str) -> Arc<dyn Registry> {
    Arc::new(PrefixedRegistry { underlying: new_registry(), prefix: prefix.to_string() })
}

/// Go `NewPrefixedChildRegistry`.
pub fn new_prefixed_child_registry(parent: Arc<dyn Registry>, prefix: &str) -> Arc<dyn Registry> {
    Arc::new(PrefixedRegistry { underlying: parent, prefix: prefix.to_string() })
}

impl Registry for PrefixedRegistry {
    fn each(&self, f: &mut dyn FnMut(&str, &Metric)) {
        self.each_with_prefix("", f)
    }
    fn each_with_prefix(&self, prefix: &str, f: &mut dyn FnMut(&str, &Metric)) {
        // Go's findPrefix: the prefixes accumulate down to the StandardRegistry, parent first.
        self.underlying.each_with_prefix(&format!("{}{}", self.prefix, prefix), f)
    }
    fn get(&self, name: &str) -> Option<Metric> {
        self.underlying.get(&format!("{}{}", self.prefix, name))
    }
    fn get_or_register(&self, name: &str, make: &dyn Fn() -> Metric) -> Metric {
        self.underlying.get_or_register(&format!("{}{}", self.prefix, name), make)
    }
    fn register(&self, name: &str, m: Metric) -> Result<(), DuplicateMetric> {
        self.underlying.register(&format!("{}{}", self.prefix, name), m)
    }
    fn run_healthchecks(&self) {
        self.underlying.run_healthchecks()
    }
    fn get_all(&self) -> BTreeMap<String, BTreeMap<String, MetricValue>> {
        self.underlying.get_all()
    }
    fn unregister(&self, name: &str) {
        self.underlying.unregister(&format!("{}{}", self.prefix, name))
    }
    fn unregister_all(&self) {
        self.underlying.unregister_all()
    }
}

/// Go `DefaultRegistry`.
pub fn default_registry() -> &'static Arc<dyn Registry> {
    static R: OnceLock<Arc<dyn Registry>> = OnceLock::new();
    R.get_or_init(new_registry)
}

/// Go `EphemeralRegistry`.
pub fn ephemeral_registry() -> &'static Arc<dyn Registry> {
    static R: OnceLock<Arc<dyn Registry>> = OnceLock::new();
    R.get_or_init(new_registry)
}

/// Go `AccountingRegistry` (used by swarm).
pub fn accounting_registry() -> &'static Arc<dyn Registry> {
    static R: OnceLock<Arc<dyn Registry>> = OnceLock::new();
    R.get_or_init(new_registry)
}

/// Runs `f` with `r`, or the default registry when `r` is `None` (Go's `nil == r` check).
pub fn with_registry<T>(r: Option<&dyn Registry>, f: impl FnOnce(&dyn Registry) -> T) -> T {
    match r {
        Some(r) => f(r),
        None => f(&**default_registry()),
    }
}

/// Go `metrics.Each`.
pub fn each(f: &mut dyn FnMut(&str, &Metric)) {
    default_registry().each(f)
}

/// Go `metrics.Get`.
pub fn get(name: &str) -> Option<Metric> {
    default_registry().get(name)
}

/// Go `metrics.GetOrRegister`.
pub fn get_or_register(name: &str, make: &dyn Fn() -> Metric) -> Metric {
    default_registry().get_or_register(name, make)
}

/// Go `metrics.Register`.
pub fn register(name: &str, m: Metric) -> Result<(), DuplicateMetric> {
    default_registry().register(name, m)
}

/// Go `metrics.MustRegister`.
pub fn must_register(name: &str, m: Metric) {
    if let Err(e) = register(name, m) {
        panic!("{e}");
    }
}

/// Go `metrics.RunHealthchecks`.
pub fn run_healthchecks() {
    default_registry().run_healthchecks()
}

/// Go `metrics.Unregister`.
pub fn unregister(name: &str) {
    default_registry().unregister(name)
}

/// Go `metrics.UnregisterAll`.
pub fn unregister_all() {
    default_registry().unregister_all()
}

// ---------------------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------------------

/// `json.Marshal(map[string]map[string]interface{})`: sorted keys, Go float formatting.
pub fn marshal_all(all: &BTreeMap<String, BTreeMap<String, MetricValue>>) -> Result<String, String> {
    let mut out = String::from("{");
    for (i, (name, values)) in all.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&json_string(name));
        out.push_str(":{");
        for (j, (k, v)) in values.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            out.push_str(&json_string(k));
            out.push(':');
            match v {
                MetricValue::Int(n) => out.push_str(&n.to_string()),
                MetricValue::Float(f) => match json_f64(*f) {
                    Some(s) => out.push_str(&s),
                    None => return Err(format!("json: unsupported value: {}", crate::gofmt::fmt_v_f64(*f))),
                },
                MetricValue::Str(s) => out.push_str(&json_string(s)),
                MetricValue::Nil => out.push_str("null"),
            }
        }
        out.push('}');
    }
    out.push('}');
    Ok(out)
}

/// Go `WriteJSONOnce`: `json.NewEncoder(w).Encode(r)`; an encoding error writes nothing.
pub fn write_json_once(r: &dyn Registry, w: &mut dyn std::io::Write) {
    if let Ok(s) = r.marshal_json() {
        let _ = w.write_all(s.as_bytes());
        let _ = w.write_all(b"\n");
    }
}

/// Go `WriteJSON`: writes the registry as JSON every `d` (blocks forever).
pub fn write_json(r: &dyn Registry, d: std::time::Duration, w: &mut dyn std::io::Write) {
    loop {
        std::thread::sleep(d);
        write_json_once(r, w);
    }
}
