//! Ports of `metrics/sample_test.go`. Go seeds the global generator with `rand.Seed(1)` and
//! asserts exact statistics; `quorum_metrics::gorand` reproduces Go's generator bit for bit,
//! so the same numbers must come out here. The generator is process-global, so the tests
//! serialize on a lock.

use quorum_metrics::*;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static RAND_LOCK: Mutex<()> = Mutex::new(());

fn seeded(seed: i64) -> std::sync::MutexGuard<'static, ()> {
    set_enabled(true);
    let g = RAND_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    rand_seed(seed);
    g
}

fn new_exp_decay(reservoir: usize, alpha: f64) -> Arc<ExpDecaySample> {
    // `ExpDecaySample::new` hides the concrete type behind `Arc<dyn Sample>`; tests need
    // `update_with`, so use the concrete constructor.
    Arc::new(ExpDecaySample::concrete(reservoir, alpha))
}

#[test]
fn exp_decay_sample_10_100_1000() {
    let _g = seeded(1);
    for (n, reservoir, alpha, size) in [(10, 100, 0.99, 10), (100, 1000, 0.01, 100), (1000, 100, 0.99, 100)] {
        let s = ExpDecaySample::new(reservoir, alpha);
        for i in 0..n {
            s.update(i);
        }
        assert_eq!(s.count(), n);
        assert_eq!(s.size(), size);
        assert_eq!(s.values().len(), size);
        for v in s.values() {
            assert!((0..=n).contains(&v), "out of range [0, {n}): {v}");
        }
    }
}

#[test]
fn exp_decay_sample_nanosecond_regression() {
    let _g = seeded(1);
    let s = ExpDecaySample::new(100, 0.99);
    for _ in 0..100 {
        s.update(10);
    }
    std::thread::sleep(Duration::from_millis(1));
    for _ in 0..100 {
        s.update(20);
    }
    let v = s.values();
    let avg = v.iter().map(|x| *x as f64).sum::<f64>() / v.len() as f64;
    assert!((14.0..=16.0).contains(&avg), "out of range [14, 16]: {avg}");
}

#[test]
fn exp_decay_sample_rescale() {
    let _g = seeded(1);
    let s = new_exp_decay(2, 0.001);
    let now = Instant::now();
    s.update_with(now, 1, rand_f64_for_tests());
    s.update_with(now + Duration::from_secs(3600) + Duration::from_micros(1), 1, rand_f64_for_tests());
    assert!(s.keys().iter().all(|k| *k != 0.0), "v.k == 0.0");
}

fn rand_f64_for_tests() -> f64 {
    quorum_metrics::gorand::GoRand::new(7).float64()
}

fn check_exp_decay_statistics(s: &dyn Sample) {
    assert_eq!(s.count(), 10000);
    assert_eq!(s.min(), 107);
    assert_eq!(s.max(), 10000);
    assert_eq!(s.mean(), 4965.98);
    assert_eq!(s.std_dev(), 2959.825156930727);
    let ps = s.percentiles(&[0.5, 0.75, 0.99]);
    assert_eq!(ps[0], 4615.0);
    assert_eq!(ps[1], 7672.0);
    assert_eq!(ps[2], 9998.99);
}

#[test]
fn exp_decay_sample_statistics_and_snapshot() {
    let _g = seeded(1);
    let now = Instant::now();
    let s = new_exp_decay(100, 0.99);
    for i in 1..=10000i64 {
        s.update_with(now + Duration::from_nanos(i as u64), i, quorum_metrics::rand_f64_global());
    }
    check_exp_decay_statistics(&*s);

    rand_seed(1);
    let s = new_exp_decay(100, 0.99);
    for i in 1..=10000i64 {
        s.update_with(now + Duration::from_nanos(i as u64), i, quorum_metrics::rand_f64_global());
    }
    let snapshot = s.snapshot();
    s.update(1);
    check_exp_decay_statistics(&snapshot);
}

#[test]
fn uniform_sample() {
    let _g = seeded(1);
    let s = UniformSample::new(100);
    for i in 0..1000 {
        s.update(i);
    }
    assert_eq!(s.count(), 1000);
    assert_eq!(s.size(), 100);
    assert_eq!(s.values().len(), 100);
    assert!(s.values().iter().all(|v| (0..=1000).contains(v)));
}

#[test]
fn uniform_sample_includes_tail() {
    let _g = seeded(1);
    let s = UniformSample::new(100);
    for i in 0..100 {
        s.update(i);
    }
    let sum: i64 = s.values().iter().sum();
    assert_eq!(sum, 99 * 100 / 2);
}

fn check_uniform_statistics(s: &dyn Sample) {
    assert_eq!(s.count(), 10000);
    assert_eq!(s.min(), 37);
    assert_eq!(s.max(), 9989);
    assert_eq!(s.mean(), 4748.14);
    assert_eq!(s.std_dev(), 2826.684117548333);
    let ps = s.percentiles(&[0.5, 0.75, 0.99]);
    assert_eq!(ps[0], 4599.0);
    assert_eq!(ps[1], 7380.5);
    assert!((9986.429999999998 - ps[2]).abs() <= 0.00000000001, "99th percentile {}", ps[2]);
}

#[test]
fn uniform_sample_statistics_and_snapshot() {
    let _g = seeded(1);
    let s = UniformSample::new(100);
    for i in 1..=10000 {
        s.update(i);
    }
    check_uniform_statistics(&*s);

    rand_seed(1);
    let s = UniformSample::new(100);
    for i in 1..=10000 {
        s.update(i);
    }
    let snapshot = s.snapshot();
    s.update(1);
    check_uniform_statistics(&snapshot);
}

#[test]
fn uniform_sample_concurrent_update_count() {
    let _g = seeded(1);
    let s = UniformSample::new(100);
    for i in 0..100 {
        s.update(i);
    }
    let s2 = s.clone();
    let quit = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let q = quit.clone();
    let h = std::thread::spawn(move || {
        while !q.load(std::sync::atomic::Ordering::SeqCst) {
            s2.update(12345);
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    for _ in 0..200 {
        s.count();
        std::thread::sleep(Duration::from_millis(1));
    }
    quit.store(true, std::sync::atomic::Ordering::SeqCst);
    h.join().unwrap();
}

#[test]
fn sample_functions_edge_cases() {
    let _g = seeded(1);
    assert_eq!(sample_max(&[]), 0);
    assert_eq!(sample_min(&[]), 0);
    assert_eq!(sample_mean(&[]), 0.0);
    assert_eq!(sample_variance(&[]), 0.0);
    assert_eq!(sample_percentiles(&mut [], &[0.5]), vec![0.0]);
    assert_eq!(sample_percentile(&mut [5, 1, 3], 0.0), 1.0);
    assert_eq!(sample_percentile(&mut [5, 1, 3], 1.0), 5.0);
    assert_eq!(sample_sum(&[i64::MAX, 1]), i64::MIN); // wraps like Go
}

#[test]
fn resetting_sample_snapshot_clears() {
    let _g = seeded(1);
    let s = resetting_sample(UniformSample::new(10));
    s.update(4);
    s.update(6);
    let snap = s.snapshot();
    assert_eq!((snap.count(), snap.sum()), (2, 10));
    assert_eq!(s.count(), 0);
}

#[test]
fn go_rand_matches_go_math_rand_seed_1() {
    // First values of Go's `rand.New(rand.NewSource(1))`: Int63 stream
    // 5577006791947779410, 8674665223082153551, 6129484611666145821, 4037200794235010051.
    let mut r = quorum_metrics::gorand::GoRand::new(1);
    assert_eq!(r.int63(), 5577006791947779410);
    assert_eq!(r.int63(), 8674665223082153551);
    assert_eq!(r.int63(), 6129484611666145821);
    assert_eq!(r.int63(), 4037200794235010051);
}
