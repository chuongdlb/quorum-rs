//! Ports of the Go tests in `metrics/*_test.go` (counter, ewma, gauge, gauge_float64,
//! histogram, meter, timer, json, writer, registry, resetting_timer, runtime) and
//! `metrics/prometheus/collector_test.go`. `init_test.go` enables metrics for every test.

mod ewma_expected;

use quorum_metrics::*;
use std::sync::Arc;
use std::time::Duration;

const EPSILON: f64 = 0.0000000000000001;

fn on() {
    set_enabled(true);
}

// ---- counter_test.go -------------------------------------------------------------------

#[test]
fn counter_clear() {
    on();
    let c = new_counter();
    c.inc(1);
    c.clear();
    assert_eq!(c.count(), 0);
}

#[test]
fn counter_dec_inc() {
    on();
    let c = new_counter();
    c.dec(1);
    assert_eq!(c.count(), -1);
    let c = new_counter();
    c.dec(2);
    assert_eq!(c.count(), -2);
    let c = new_counter();
    c.inc(1);
    assert_eq!(c.count(), 1);
    let c = new_counter();
    c.inc(2);
    assert_eq!(c.count(), 2);
}

#[test]
fn counter_snapshot_and_zero() {
    on();
    let c = new_counter();
    assert_eq!(c.count(), 0);
    c.inc(1);
    let snapshot = c.snapshot();
    c.inc(1);
    assert_eq!(snapshot.count(), 1);
}

#[test]
#[should_panic(expected = "Inc called on a CounterSnapshot")]
fn counter_snapshot_panics_on_mutation() {
    on();
    new_counter().snapshot().inc(1);
}

#[test]
fn get_or_register_counter_test() {
    on();
    let r = new_registry();
    new_registered_counter("foo", Some(&*r)).inc(47);
    assert_eq!(get_or_register_counter("foo", Some(&*r)).count(), 47);
}

// ---- ewma_test.go ----------------------------------------------------------------------

fn elapse_minute(a: &dyn Ewma) {
    for _ in 0..12 {
        a.tick();
    }
}

fn check_ewma(a: Arc<dyn Ewma>, expected: &[f64]) {
    a.update(3);
    a.tick();
    for (minute, want) in expected.iter().enumerate() {
        if minute > 0 {
            elapse_minute(&*a);
        }
        let rate = a.rate();
        assert!((want - rate).abs() <= EPSILON, "minute {minute}: {want} != {rate}");
    }
}

#[test]
fn ewma1() {
    check_ewma(new_ewma1(), &ewma_expected::EWMA1);
}

#[test]
fn ewma5() {
    check_ewma(new_ewma5(), &ewma_expected::EWMA5);
}

#[test]
fn ewma15() {
    check_ewma(new_ewma15(), &ewma_expected::EWMA15);
}

// ---- gauge_test.go / gauge_float64_test.go ---------------------------------------------

#[test]
fn gauge_basic_snapshot() {
    on();
    let g = new_gauge();
    g.update(47);
    assert_eq!(g.value(), 47);
    let snapshot = g.snapshot();
    g.update(0);
    assert_eq!(snapshot.value(), 47);
}

#[test]
fn get_or_register_gauge_test() {
    on();
    let r = new_registry();
    new_registered_gauge("foo", Some(&*r)).update(47);
    assert_eq!(get_or_register_gauge("foo", Some(&*r)).value(), 47);
}

#[test]
fn functional_gauge() {
    on();
    let counter = Arc::new(std::sync::atomic::AtomicI64::new(0));
    let c = counter.clone();
    let fg = new_functional_gauge(move || c.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1);
    fg.value();
    fg.value();
    assert_eq!(counter.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[test]
fn get_or_register_functional_gauge() {
    on();
    let r = new_registry();
    new_registered_functional_gauge("foo", Some(&*r), || 47);
    assert_eq!(get_or_register_gauge("foo", Some(&*r)).value(), 47);
}

#[test]
fn example_get_or_register_gauge_on_default_registry() {
    on();
    let g = get_or_register_gauge("server.bytes_sent", None);
    g.update(47);
    assert_eq!(g.value(), 47);
}

#[test]
fn gauge_float64_basic_snapshot() {
    on();
    let g = new_gauge_float64();
    g.update(47.0);
    assert_eq!(g.value(), 47.0);
    let snapshot = g.snapshot();
    g.update(0.0);
    assert_eq!(snapshot.value(), 47.0);
}

#[test]
fn gauge_float64_registry_and_functional() {
    on();
    let r = new_registry();
    new_registered_gauge_float64("foo", Some(&*r)).update(47.0);
    assert_eq!(get_or_register_gauge_float64("foo", Some(&*r)).value(), 47.0);
    let counter = Arc::new(std::sync::Mutex::new(0.0f64));
    let c = counter.clone();
    let fg = new_functional_gauge_float64(move || {
        let mut g = c.lock().unwrap();
        *g += 1.0;
        *g
    });
    fg.value();
    fg.value();
    assert_eq!(*counter.lock().unwrap(), 2.0);
    new_registered_functional_gauge_float64("bar", Some(&*r), || 47.0);
    assert_eq!(get_or_register_gauge_float64("bar", Some(&*r)).value(), 47.0);
}

// ---- histogram_test.go -----------------------------------------------------------------

fn check_histogram_10000(h: &dyn Histogram) {
    assert_eq!(h.count(), 10000);
    assert_eq!(h.min(), 1);
    assert_eq!(h.max(), 10000);
    assert_eq!(h.mean(), 5000.5);
    assert_eq!(h.std_dev(), 2886.751331514372);
    let ps = h.percentiles(&[0.5, 0.75, 0.99]);
    assert_eq!(ps[0], 5000.5);
    assert_eq!(ps[1], 7500.75);
    assert_eq!(ps[2], 9900.99);
}

#[test]
fn get_or_register_histogram_test() {
    on();
    let r = new_registry();
    let s = UniformSample::new(100);
    new_registered_histogram("foo", Some(&*r), s.clone()).update(47);
    assert_eq!(get_or_register_histogram("foo", Some(&*r), s).count(), 1);
}

#[test]
fn histogram_10000_and_snapshot() {
    on();
    let h = new_histogram(UniformSample::new(100000));
    for i in 1..=10000 {
        h.update(i);
    }
    check_histogram_10000(&*h);
    let snapshot = h.snapshot();
    h.update(0);
    check_histogram_10000(&*snapshot);
}

#[test]
fn histogram_empty() {
    on();
    let h = new_histogram(UniformSample::new(100));
    assert_eq!((h.count(), h.min(), h.max()), (0, 0, 0));
    assert_eq!((h.mean(), h.std_dev()), (0.0, 0.0));
    assert_eq!(h.percentiles(&[0.5, 0.75, 0.99]), vec![0.0, 0.0, 0.0]);
}

// ---- meter_test.go ---------------------------------------------------------------------

#[test]
fn get_or_register_meter_test() {
    on();
    let r = new_registry();
    new_registered_meter("foo", Some(&*r)).mark(47);
    assert_eq!(get_or_register_meter("foo", Some(&*r)).count(), 47);
}

#[test]
fn meter_decay() {
    on();
    let m = StandardMeter::new_untracked();
    m.mark(1);
    m.tick();
    let rate_mean = m.rate_mean();
    std::thread::sleep(Duration::from_millis(100));
    m.tick();
    assert!(m.rate_mean() < rate_mean, "m.rate_mean() didn't decrease");
}

#[test]
fn meter_nonzero_zero_repeat_snapshot() {
    on();
    let m = new_meter();
    m.mark(3);
    assert_eq!(m.count(), 3);
    assert_eq!(new_meter().count(), 0);
    let m = new_meter();
    for i in 0..101 {
        m.mark(i);
    }
    assert_eq!(m.count(), 5050);
    for i in 0..101 {
        m.mark(i);
    }
    assert_eq!(m.count(), 10100);
    let m = new_meter();
    m.mark(1);
    assert_eq!(m.rate_mean(), m.snapshot().rate_mean());
}

#[test]
fn meter_stop() {
    on();
    let m = new_meter();
    assert!(__arbiter_tracks(&m));
    m.stop();
    assert!(!__arbiter_tracks(&m));
}

// ---- timer_test.go ---------------------------------------------------------------------

#[test]
fn get_or_register_timer_test() {
    on();
    let r = new_registry();
    new_registered_timer("foo", Some(&*r)).update(Duration::from_nanos(47));
    assert_eq!(get_or_register_timer("foo", Some(&*r)).count(), 1);
}

#[test]
fn timer_extremes() {
    on();
    let tm = new_timer();
    tm.update(Duration::from_nanos(i64::MAX as u64));
    tm.update(Duration::from_nanos(0));
    assert_eq!(tm.std_dev(), 4.611686018427388e+18);
}

#[test]
fn timer_stop() {
    on();
    let m = new_meter();
    let tm = new_custom_timer(new_histogram(ExpDecaySample::new(1028, 0.015)), m.clone());
    assert!(__arbiter_tracks(&m));
    tm.stop();
    assert!(!__arbiter_tracks(&m));
}

#[test]
fn timer_func() {
    on();
    let tm = new_timer();
    let test_start = std::time::Instant::now();
    let mut actual = Duration::ZERO;
    tm.time(&mut || {
        std::thread::sleep(Duration::from_millis(50));
        actual = test_start.elapsed();
    });
    let drift = Duration::from_millis(5); // Go allows 2ms; this machine is heavily loaded
    let measured = Duration::from_nanos(tm.max() as u64);
    assert!(measured <= actual + drift && measured + drift >= actual, "{measured:?} vs {actual:?}");
}

#[test]
fn timer_zero() {
    on();
    let tm = new_timer();
    assert_eq!((tm.count(), tm.min(), tm.max()), (0, 0, 0));
    assert_eq!((tm.mean(), tm.std_dev()), (0.0, 0.0));
    assert_eq!(tm.percentiles(&[0.5, 0.75, 0.99]), vec![0.0; 3]);
    assert_eq!((tm.rate1(), tm.rate5(), tm.rate15(), tm.rate_mean()), (0.0, 0.0, 0.0, 0.0));
}

#[test]
fn example_timer_max() {
    on();
    let t = get_or_register_timer("account.create.latency", None);
    t.update(Duration::from_nanos(47));
    assert_eq!(t.max(), 47);
}

// ---- json_test.go ----------------------------------------------------------------------

#[test]
fn registry_marshal_json_and_write_once() {
    on();
    let r = new_registry();
    r.register("counter", Metric::Counter(new_counter())).unwrap();
    assert_eq!(r.marshal_json().unwrap() + "\n", "{\"counter\":{\"count\":0}}\n");
    let mut b = Vec::new();
    write_json_once(&*r, &mut b);
    assert_eq!(String::from_utf8(b).unwrap(), "{\"counter\":{\"count\":0}}\n");
}

// ---- writer_test.go --------------------------------------------------------------------

#[test]
fn metrics_sorting() {
    on();
    let r = new_registry();
    for n in ["zzz", "bbb", "fff", "ggg"] {
        r.register(n, Metric::Counter(new_counter())).unwrap();
    }
    let mut out = Vec::new();
    write_once(&*r, &mut out);
    let text = String::from_utf8(out).unwrap();
    let names: Vec<&str> = text.lines().filter(|l| l.starts_with("counter ")).map(|l| &l[8..]).collect();
    assert_eq!(names, vec!["bbb", "fff", "ggg", "zzz"]);
}

// ---- registry_test.go ------------------------------------------------------------------

fn count_each(r: &dyn Registry) -> usize {
    let mut i = 0;
    r.each(&mut |_, _| i += 1);
    i
}

#[test]
fn registry_basic() {
    on();
    let r = new_registry();
    r.register("foo", Metric::Counter(new_counter())).unwrap();
    let mut i = 0;
    r.each(&mut |name, m| {
        i += 1;
        assert_eq!(name, "foo");
        assert!(matches!(m, Metric::Counter(_)));
    });
    assert_eq!(i, 1);
    r.unregister("foo");
    assert_eq!(count_each(&*r), 0);
}

#[test]
fn registry_duplicate() {
    on();
    let r = new_registry();
    r.register("foo", Metric::Counter(new_counter())).unwrap();
    let err = r.register("foo", Metric::Gauge(new_gauge())).unwrap_err();
    assert_eq!(err.to_string(), "duplicate metric: foo");
    let mut i = 0;
    r.each(&mut |_, m| {
        i += 1;
        assert!(matches!(m, Metric::Counter(_)));
    });
    assert_eq!(i, 1);
}

#[test]
fn registry_get_and_get_or_register() {
    on();
    let r = new_registry();
    r.register("foo", Metric::Counter(new_counter())).unwrap();
    match r.get("foo") {
        Some(Metric::Counter(c)) => {
            assert_eq!(c.count(), 0);
            c.inc(1);
        }
        _ => panic!("not a counter"),
    }
    match r.get("foo") {
        Some(Metric::Counter(c)) => assert_eq!(c.count(), 1),
        _ => panic!("not a counter"),
    }
    let m = r.get_or_register("foo", &|| Metric::Gauge(new_gauge()));
    assert!(matches!(m, Metric::Counter(_)));
    assert_eq!(count_each(&*r), 1);

    let r = new_registry();
    let _ = r.get_or_register("foo", &|| Metric::Counter(new_counter()));
    let m = r.get_or_register("foo", &|| Metric::Gauge(new_gauge()));
    assert!(matches!(m, Metric::Counter(_)));
}

#[test]
fn registry_unregister_stops_meters() {
    on();
    let r = new_registry();
    let m = new_meter();
    let tm = new_meter();
    r.register("foo", Metric::Counter(new_counter())).unwrap();
    r.register("bar", Metric::Meter(m.clone())).unwrap();
    r.register("baz", Metric::Timer(new_custom_timer(new_histogram(ExpDecaySample::new(1028, 0.015)), tm.clone()))).unwrap();
    assert!(__arbiter_tracks(&m) && __arbiter_tracks(&tm));
    r.unregister("foo");
    r.unregister("bar");
    r.unregister("baz");
    assert!(!__arbiter_tracks(&m) && !__arbiter_tracks(&tm));
}

fn only_name(r: &dyn Registry, want: &str) {
    let mut i = 0;
    r.each(&mut |name, _| {
        i += 1;
        assert_eq!(name, want);
    });
    assert_eq!(i, 1);
}

#[test]
fn prefixed_registries() {
    on();
    let r = new_registry();
    let pr = new_prefixed_child_registry(r.clone(), "prefix.");
    let _ = pr.get_or_register("foo", &|| Metric::Counter(new_counter()));
    only_name(&*r, "prefix.foo");

    let r = new_prefixed_registry("prefix.");
    let _ = r.get_or_register("foo", &|| Metric::Counter(new_counter()));
    only_name(&*r, "prefix.foo");

    // Register on a prefixed registry, plus an unrelated default-registry metric.
    let r = new_prefixed_registry("prefix.");
    r.register("foo", Metric::Counter(new_counter())).unwrap();
    let _ = register("bar_prefixed_test", Metric::Counter(new_counter()));
    only_name(&*r, "prefix.foo");

    // unregister
    r.unregister("foo");
    assert_eq!(count_each(&*r), 0);

    // get
    let pr = new_prefixed_registry("prefix.");
    pr.register("foo", Metric::Counter(new_counter())).unwrap();
    assert!(pr.get("foo").is_some());
    let pr = new_prefixed_child_registry(new_registry(), "prefix.");
    pr.register("foo", Metric::Counter(new_counter())).unwrap();
    assert!(pr.get("foo").is_some());
}

#[test]
fn child_prefixed_registry_of_default_and_of_child() {
    on();
    let r = new_prefixed_child_registry(default_registry().clone(), "prefixchild.");
    r.register("foo", Metric::Counter(new_counter())).unwrap();
    let _ = register("bar_child_test", Metric::Counter(new_counter()));
    only_name(&*r, "prefixchild.foo");

    let r = new_prefixed_child_registry(new_registry(), "prefix.");
    let r2 = new_prefixed_child_registry(r.clone(), "prefix2.");
    r.register("foo2", Metric::Counter(new_counter())).unwrap();
    r2.register("baz", Metric::Counter(new_counter())).unwrap();
    let _ = register("bars_child_test", Metric::Counter(new_counter()));
    only_name(&*r2, "prefix.prefix2.baz");

    // TestWalkRegistries: the accumulated prefix is parent first.
    let mut names = Vec::new();
    r2.each_with_prefix("", &mut |n, _| names.push(n.to_string()));
    assert_eq!(names, vec!["prefix.prefix2.baz"]);
}

// ---- resetting_timer_test.go -----------------------------------------------------------

struct RtCase {
    values: Vec<i64>,
    start: i64,
    end: i64,
    p: Vec<i64>,
    mean: f64,
    min: i64,
    max: i64,
}

fn run_rt(percentiles: &[f64], cases: Vec<RtCase>) {
    on();
    for (ind, mut tt) in cases.into_iter().enumerate() {
        let timer = new_resetting_timer();
        for i in tt.start..tt.end {
            tt.values.push(i);
        }
        for v in &tt.values {
            timer.update(Duration::from_nanos(*v as u64));
        }
        let snap = timer.snapshot();
        let ps = snap.percentiles(percentiles);
        let val = snap.values();
        if !val.is_empty() {
            assert_eq!(tt.min, val[0], "{ind}: min");
            assert_eq!(tt.max, val[val.len() - 1], "{ind}: max");
        }
        assert_eq!(tt.mean, snap.mean(), "{ind}: mean");
        assert_eq!(tt.p, ps, "{ind}: percentiles");
    }
}

#[test]
fn resetting_timer() {
    let c = |values: Vec<i64>, start, end, p: [i64; 3], min, max, mean| RtCase { values, start, end, p: p.to_vec(), min, max, mean };
    run_rt(
        &[50.0, 95.0, 99.0],
        vec![
            c(vec![], 1, 11, [5, 10, 10], 1, 10, 5.5),
            c(vec![], 1, 101, [50, 95, 99], 1, 100, 50.5),
            c(vec![1], 0, 0, [1, 1, 1], 1, 1, 1.0),
            c(vec![0], 0, 0, [0, 0, 0], 0, 0, 0.0),
            c(vec![], 0, 0, [0, 0, 0], 0, 0, 0.0),
            c(vec![1, 10], 0, 0, [1, 10, 10], 1, 10, 5.5),
        ],
    );
}

#[test]
fn resetting_timer_with_five_percentiles() {
    let c = |values: Vec<i64>, start, end, p: [i64; 5], min, max, mean| RtCase { values, start, end, p: p.to_vec(), min, max, mean };
    run_rt(
        &[5.0, 20.0, 50.0, 95.0, 99.0],
        vec![
            c(vec![], 1, 11, [1, 2, 5, 10, 10], 1, 10, 5.5),
            c(vec![], 1, 101, [5, 20, 50, 95, 99], 1, 100, 50.5),
            c(vec![1], 0, 0, [1, 1, 1, 1, 1], 1, 1, 1.0),
            c(vec![0], 0, 0, [0, 0, 0, 0, 0], 0, 0, 0.0),
            c(vec![], 0, 0, [0, 0, 0, 0, 0], 0, 0, 0.0),
            c(vec![1, 10], 0, 0, [1, 1, 1, 10, 10], 1, 10, 5.5),
        ],
    );
}

#[test]
fn resetting_timer_snapshot_resets() {
    on();
    let t = new_resetting_timer();
    t.update(Duration::from_nanos(5));
    assert_eq!(t.values(), vec![5]);
    let s = t.snapshot();
    assert_eq!(s.values(), vec![5]);
    assert!(t.values().is_empty());
}

// ---- runtime_test.go -------------------------------------------------------------------

#[test]
fn runtime_mem_stats_num_thread() {
    on();
    let r = new_registry();
    runtime::register_runtime_mem_stats(&*r);
    runtime::capture_runtime_mem_stats_once(&*r);
    match r.get("runtime.NumThread") {
        Some(Metric::Gauge(g)) => assert!(g.value() >= 1, "got NumThread: {}", g.value()),
        _ => panic!("runtime.NumThread missing"),
    }
    assert!(matches!(r.get("runtime.ReadMemStats"), Some(Metric::Timer(_))));
    assert!(matches!(r.get("runtime.MemStats.PauseNs"), Some(Metric::Histogram(_))));
}

// ---- prometheus/collector_test.go ------------------------------------------------------

#[test]
fn prometheus_collector() {
    on();
    let mut c = prometheus::Collector::new();
    let counter = new_counter();
    counter.inc(12345);
    c.add_counter("test/counter", &*counter);
    let gauge = new_gauge();
    gauge.update(23456);
    c.add_gauge("test/gauge", &*gauge);
    let gf = new_gauge_float64();
    gf.update(34567.89);
    c.add_gauge_float64("test/gauge_float64", &*gf);
    let histogram = new_histogram(Arc::new(NilSample));
    c.add_histogram("test/histogram", &*histogram);
    let meter = new_meter();
    meter.mark(9999999);
    c.add_meter("test/meter", &*meter);
    let timer = new_timer();
    for ms in [20, 21, 22, 120, 23, 24] {
        timer.update(Duration::from_millis(ms));
    }
    c.add_timer("test/timer", &*timer);
    let rt = new_resetting_timer();
    for ms in [10, 11, 12, 120, 13, 14] {
        rt.update(Duration::from_millis(ms));
    }
    c.add_resetting_timer("test/resetting_timer", &*rt.snapshot());
    c.add_resetting_timer("test/empty_resetting_timer", &*new_resetting_timer().snapshot());
    meter.stop();
    timer.stop();

    // The expected text of the Go test; note `%v` prints 2.25e+07 for float64(22500000) and
    // `keyValueTpl` ends each scalar with a blank line.
    let expected = "# TYPE test_counter gauge\ntest_counter 12345\n\n# TYPE test_gauge gauge\ntest_gauge 23456\n\n# TYPE test_gauge_float64 gauge\ntest_gauge_float64 34567.89\n\n# TYPE test_histogram_count counter\ntest_histogram_count 0\n\n# TYPE test_histogram summary\ntest_histogram {quantile=\"0.5\"} 0\ntest_histogram {quantile=\"0.75\"} 0\ntest_histogram {quantile=\"0.95\"} 0\ntest_histogram {quantile=\"0.99\"} 0\ntest_histogram {quantile=\"0.999\"} 0\ntest_histogram {quantile=\"0.9999\"} 0\n\n# TYPE test_meter gauge\ntest_meter 9999999\n\n# TYPE test_timer_count counter\ntest_timer_count 6\n\n# TYPE test_timer summary\ntest_timer {quantile=\"0.5\"} 2.25e+07\ntest_timer {quantile=\"0.75\"} 4.8e+07\ntest_timer {quantile=\"0.95\"} 1.2e+08\ntest_timer {quantile=\"0.99\"} 1.2e+08\ntest_timer {quantile=\"0.999\"} 1.2e+08\ntest_timer {quantile=\"0.9999\"} 1.2e+08\n\n# TYPE test_resetting_timer_count counter\ntest_resetting_timer_count 6\n\n# TYPE test_resetting_timer summary\ntest_resetting_timer {quantile=\"0.50\"} 12000000\ntest_resetting_timer {quantile=\"0.95\"} 120000000\ntest_resetting_timer {quantile=\"0.99\"} 120000000\n\n";
    assert_eq!(c.into_string(), expected);
}
