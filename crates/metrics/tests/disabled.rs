//! Zero cost when disabled: without `--metrics` every constructor returns a `Nil*` value
//! whose operations do nothing, no meter reaches the arbiter, and nothing is registered
//! unless the caller registers it. (This binary never enables metrics.)

use quorum_metrics::*;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn scan_args_matches_go_init() {
    let s = |v: &[&str]| scan_args(v.iter().map(|x| x.to_string()));
    assert_eq!(s(&["geth"]), (false, false));
    assert_eq!(s(&["geth", "--metrics"]), (true, false));
    assert_eq!(s(&["geth", "-metrics", "--metrics.expensive"]), (true, true));
    assert_eq!(s(&["geth", "metrics.expensive"]), (false, true));
    assert_eq!(s(&["geth", "--metrics=true", "--metricsx", "--metrics.influxdb"]), (false, false));
}

#[test]
fn disabled_constructors_are_nil() {
    assert!(!enabled() && !enabled_expensive());
    let c = new_counter();
    c.inc(5);
    assert_eq!(c.count(), 0);
    let g = new_gauge();
    g.update(9);
    assert_eq!(g.value(), 0);
    let gf = new_gauge_float64();
    gf.update(9.5);
    assert_eq!(gf.value(), 0.0);
    let m = new_meter();
    m.mark(3);
    assert_eq!(m.count(), 0);
    assert!(!__arbiter_tracks(&m), "a nil meter must not reach the arbiter");
    let h = new_histogram(ExpDecaySample::new(10, 0.5));
    h.update(1);
    assert_eq!(h.count(), 0);
    assert_eq!(h.percentiles(&[0.5, 0.9]), vec![0.0, 0.0]);
    let t = new_timer();
    t.update(Duration::from_secs(1));
    assert_eq!(t.count(), 0);
    let rt = new_resetting_timer();
    rt.update(Duration::from_secs(1));
    assert!(rt.values().is_empty());
    assert!(rt.snapshot().values().is_empty());
    let hc = new_healthcheck(|h| h.unhealthy("x".into()));
    hc.check();
    assert!(hc.error().is_none());
    let s = UniformSample::new(5);
    s.update(1);
    assert_eq!(s.size(), 0);
    // process collection returns immediately
    collect_process_metrics(Duration::from_secs(1));
}

#[test]
fn forced_constructors_ignore_the_switch() {
    let c = new_counter_forced();
    c.inc(5);
    assert_eq!(c.count(), 5);
    let m = new_meter_forced();
    m.mark(2);
    assert_eq!(m.count(), 2);
    assert!(__arbiter_tracks(&m));
    m.stop();
}

#[test]
fn registering_nil_metrics_is_allowed_and_shows_zeros() {
    let r = new_registry();
    new_registered_counter("c", Some(&*r)).inc(7);
    let mut out = Vec::new();
    write_once(&*r, &mut out);
    assert_eq!(String::from_utf8(out).unwrap(), "counter c\n  count:               0\n");
    assert_eq!(r.marshal_json().unwrap(), "{\"c\":{\"count\":0}}");
    let reg: Arc<dyn Registry> = r;
    assert!(matches!(get_or_register_counter("c", Some(&*reg)).snapshot().count(), 0));
}
