//! Port of `metrics/sample.go` and `metrics/resetting_sample.go`.

use crate::enabled;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Go `t.Sub(t0).Seconds()`, which is negative when `t` precedes `t0`.
fn secs_between(t: Instant, t0: Instant) -> f64 {
    if t >= t0 {
        t.duration_since(t0).as_secs_f64()
    } else {
        -t0.duration_since(t).as_secs_f64()
    }
}

const RESCALE_THRESHOLD: Duration = Duration::from_secs(3600);

/// Go `Sample`: a statistical sample of int64 values.
pub trait Sample: Send + Sync {
    fn clear(&self);
    fn count(&self) -> i64;
    fn max(&self) -> i64;
    fn mean(&self) -> f64;
    fn min(&self) -> i64;
    fn percentile(&self, p: f64) -> f64;
    fn percentiles(&self, ps: &[f64]) -> Vec<f64>;
    fn size(&self) -> usize;
    fn snapshot(&self) -> SampleSnapshot;
    fn std_dev(&self) -> f64;
    fn sum(&self) -> i64;
    fn update(&self, v: i64);
    fn values(&self) -> Vec<i64>;
    fn variance(&self) -> f64;
}

/// Go `SampleMax`.
pub fn sample_max(values: &[i64]) -> i64 {
    values.iter().copied().max().unwrap_or(0)
}

/// Go `SampleMean`.
pub fn sample_mean(values: &[i64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    sample_sum(values) as f64 / values.len() as f64
}

/// Go `SampleMin`.
pub fn sample_min(values: &[i64]) -> i64 {
    values.iter().copied().min().unwrap_or(0)
}

/// Go `SamplePercentiles`; like Go it sorts `values` in place.
pub fn sample_percentiles(values: &mut [i64], ps: &[f64]) -> Vec<f64> {
    let mut scores = vec![0.0; ps.len()];
    let size = values.len();
    if size > 0 {
        values.sort();
        for (i, p) in ps.iter().enumerate() {
            let pos = p * (size + 1) as f64;
            scores[i] = if pos < 1.0 {
                values[0] as f64
            } else if pos >= size as f64 {
                values[size - 1] as f64
            } else {
                let lower = values[pos as usize - 1] as f64;
                let upper = values[pos as usize] as f64;
                lower + (pos - pos.floor()) * (upper - lower)
            };
        }
    }
    scores
}

/// Go `SamplePercentile`.
pub fn sample_percentile(values: &mut [i64], p: f64) -> f64 {
    sample_percentiles(values, &[p])[0]
}

/// Go `SampleStdDev`.
pub fn sample_std_dev(values: &[i64]) -> f64 {
    sample_variance(values).sqrt()
}

/// Go `SampleSum` (wrapping like Go's int64 arithmetic).
pub fn sample_sum(values: &[i64]) -> i64 {
    values.iter().fold(0i64, |a, v| a.wrapping_add(*v))
}

/// Go `SampleVariance`.
pub fn sample_variance(values: &[i64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let m = sample_mean(values);
    let mut sum = 0.0;
    for v in values {
        let d = *v as f64 - m;
        sum += d * d;
    }
    sum / values.len() as f64
}

/// Go `NilSample`.
pub struct NilSample;

impl Sample for NilSample {
    fn clear(&self) {}
    fn count(&self) -> i64 {
        0
    }
    fn max(&self) -> i64 {
        0
    }
    fn mean(&self) -> f64 {
        0.0
    }
    fn min(&self) -> i64 {
        0
    }
    fn percentile(&self, _p: f64) -> f64 {
        0.0
    }
    fn percentiles(&self, ps: &[f64]) -> Vec<f64> {
        vec![0.0; ps.len()]
    }
    fn size(&self) -> usize {
        0
    }
    fn snapshot(&self) -> SampleSnapshot {
        SampleSnapshot::new(0, Vec::new())
    }
    fn std_dev(&self) -> f64 {
        0.0
    }
    fn sum(&self) -> i64 {
        0
    }
    fn update(&self, _v: i64) {}
    fn values(&self) -> Vec<i64> {
        Vec::new()
    }
    fn variance(&self) -> f64 {
        0.0
    }
}

/// Go `SampleSnapshot`: a read-only copy of another Sample (mutating calls do not exist; Go
/// panics on them).
#[derive(Debug)]
pub struct SampleSnapshot {
    count: i64,
    // Percentile calculations sort the values in place, as in Go.
    values: Mutex<Vec<i64>>,
}

impl Clone for SampleSnapshot {
    fn clone(&self) -> Self {
        SampleSnapshot { count: self.count, values: Mutex::new(self.values.lock().unwrap_or_else(|e| e.into_inner()).clone()) }
    }
}

impl SampleSnapshot {
    /// Go `NewSampleSnapshot`.
    pub fn new(count: i64, values: Vec<i64>) -> SampleSnapshot {
        SampleSnapshot { count, values: Mutex::new(values) }
    }
}

impl Sample for SampleSnapshot {
    fn clear(&self) {
        panic!("Clear called on a SampleSnapshot");
    }
    fn count(&self) -> i64 {
        self.count
    }
    fn max(&self) -> i64 {
        sample_max(&self.values.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn mean(&self) -> f64 {
        sample_mean(&self.values.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn min(&self) -> i64 {
        sample_min(&self.values.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn percentile(&self, p: f64) -> f64 {
        sample_percentile(&mut self.values.lock().unwrap_or_else(|e| e.into_inner()), p)
    }
    fn percentiles(&self, ps: &[f64]) -> Vec<f64> {
        sample_percentiles(&mut self.values.lock().unwrap_or_else(|e| e.into_inner()), ps)
    }
    fn size(&self) -> usize {
        self.values.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
    fn snapshot(&self) -> SampleSnapshot {
        self.clone()
    }
    fn std_dev(&self) -> f64 {
        sample_std_dev(&self.values.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn sum(&self) -> i64 {
        sample_sum(&self.values.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn update(&self, _v: i64) {
        panic!("Update called on a SampleSnapshot");
    }
    fn values(&self) -> Vec<i64> {
        self.values.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn variance(&self) -> f64 {
        sample_variance(&self.values.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

// ---------------------------------------------------------------------------------------
// ExpDecaySample
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct ExpDecayItem {
    k: f64,
    v: i64,
}

/// Go `expDecaySampleHeap`: a min-heap on `k` with Go's exact sift order (it matters for
/// which value is evicted on equal keys).
struct Heap {
    s: Vec<ExpDecayItem>,
}

impl Heap {
    fn push(&mut self, s: ExpDecayItem) {
        self.s.push(s);
        let n = self.s.len() - 1;
        self.up(n);
    }
    fn pop(&mut self) -> ExpDecayItem {
        let n = self.s.len() - 1;
        self.s.swap(0, n);
        self.down(0, n);
        self.s.pop().unwrap()
    }
    fn up(&mut self, mut j: usize) {
        loop {
            if j == 0 {
                break; // Go: i == j for the root
            }
            let i = (j - 1) / 2; // parent
            if !(self.s[j].k < self.s[i].k) {
                break;
            }
            self.s.swap(i, j);
            j = i;
        }
    }
    fn down(&mut self, mut i: usize, n: usize) {
        loop {
            let j1 = 2 * i + 1;
            if j1 >= n {
                break;
            }
            let mut j = j1; // left child
            let j2 = j1 + 1;
            if j2 < n && !(self.s[j1].k < self.s[j2].k) {
                j = j2; // = 2*i + 2  // right child
            }
            if !(self.s[j].k < self.s[i].k) {
                break;
            }
            self.s.swap(i, j);
            i = j;
        }
    }
}

struct ExpDecayState {
    count: i64,
    t0: Instant,
    t1: Instant,
    values: Heap,
}

/// Go `ExpDecaySample`: a biased sample using forward decay (Cormode et al.).
pub struct ExpDecaySample {
    alpha: f64,
    reservoir_size: usize,
    state: Mutex<ExpDecayState>,
}

impl ExpDecaySample {
    /// Go `NewExpDecaySample`: a `NilSample` when metrics are disabled.
    pub fn new(reservoir_size: usize, alpha: f64) -> Arc<dyn Sample> {
        if !enabled() {
            return Arc::new(NilSample);
        }
        Arc::new(ExpDecaySample::concrete(reservoir_size, alpha))
    }

    /// The enabled-case value of `NewExpDecaySample` with its concrete type (Go tests
    /// assert `s.(*ExpDecaySample)` to call `update`).
    pub fn concrete(reservoir_size: usize, alpha: f64) -> ExpDecaySample {
        let t0 = Instant::now();
        ExpDecaySample {
            alpha,
            reservoir_size,
            state: Mutex::new(ExpDecayState { count: 0, t0, t1: t0 + RESCALE_THRESHOLD, values: Heap { s: Vec::with_capacity(reservoir_size) } }),
        }
    }

    /// The keys of the retained values (Go tests inspect `s.values.Values()`).
    #[doc(hidden)]
    pub fn keys(&self) -> Vec<f64> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).values.s.iter().map(|v| v.k).collect()
    }

    /// Go `update` with the random draw supplied (`r` is what `rand.Float64()` returned);
    /// `update` uses a fresh draw.
    pub fn update_with(&self, t: Instant, v: i64, r: f64) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.count += 1;
        if s.values.s.len() == self.reservoir_size {
            s.values.pop();
        }
        let k = (secs_between(t, s.t0) * self.alpha).exp() / r;
        s.values.push(ExpDecayItem { k, v });
        if t > s.t1 {
            let values = std::mem::take(&mut s.values.s);
            let t0 = s.t0;
            s.t0 = t;
            s.t1 = t + RESCALE_THRESHOLD;
            let scale = (-self.alpha * s.t0.saturating_duration_since(t0).as_secs_f64()).exp();
            for mut v in values {
                v.k *= scale;
                s.values.push(v);
            }
        }
    }
}

impl Sample for ExpDecaySample {
    fn clear(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.count = 0;
        s.t0 = Instant::now();
        s.t1 = s.t0 + RESCALE_THRESHOLD;
        s.values.s.clear();
    }
    fn count(&self) -> i64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).count
    }
    fn max(&self) -> i64 {
        sample_max(&self.values())
    }
    fn mean(&self) -> f64 {
        sample_mean(&self.values())
    }
    fn min(&self) -> i64 {
        sample_min(&self.values())
    }
    fn percentile(&self, p: f64) -> f64 {
        sample_percentile(&mut self.values(), p)
    }
    fn percentiles(&self, ps: &[f64]) -> Vec<f64> {
        sample_percentiles(&mut self.values(), ps)
    }
    fn size(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).values.s.len()
    }
    fn snapshot(&self) -> SampleSnapshot {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        SampleSnapshot::new(s.count, s.values.s.iter().map(|v| v.v).collect())
    }
    fn std_dev(&self) -> f64 {
        sample_std_dev(&self.values())
    }
    fn sum(&self) -> i64 {
        sample_sum(&self.values())
    }
    fn update(&self, v: i64) {
        self.update_with(Instant::now(), v, crate::rand_f64())
    }
    fn values(&self) -> Vec<i64> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).values.s.iter().map(|v| v.v).collect()
    }
    fn variance(&self) -> f64 {
        sample_variance(&self.values())
    }
}

// ---------------------------------------------------------------------------------------
// UniformSample
// ---------------------------------------------------------------------------------------

struct UniformState {
    count: i64,
    values: Vec<i64>,
}

/// Go `UniformSample`: a uniform sample using Vitter's Algorithm R.
pub struct UniformSample {
    reservoir_size: usize,
    state: Mutex<UniformState>,
}

impl UniformSample {
    /// Go `NewUniformSample`: a `NilSample` when metrics are disabled.
    pub fn new(reservoir_size: usize) -> Arc<dyn Sample> {
        if !enabled() {
            return Arc::new(NilSample);
        }
        Arc::new(UniformSample { reservoir_size, state: Mutex::new(UniformState { count: 0, values: Vec::with_capacity(reservoir_size) }) })
    }
}

impl Sample for UniformSample {
    fn clear(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.count = 0;
        s.values = Vec::with_capacity(self.reservoir_size);
    }
    fn count(&self) -> i64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).count
    }
    fn max(&self) -> i64 {
        sample_max(&self.state.lock().unwrap_or_else(|e| e.into_inner()).values)
    }
    fn mean(&self) -> f64 {
        sample_mean(&self.state.lock().unwrap_or_else(|e| e.into_inner()).values)
    }
    fn min(&self) -> i64 {
        sample_min(&self.state.lock().unwrap_or_else(|e| e.into_inner()).values)
    }
    fn percentile(&self, p: f64) -> f64 {
        sample_percentile(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()).values, p)
    }
    fn percentiles(&self, ps: &[f64]) -> Vec<f64> {
        sample_percentiles(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()).values, ps)
    }
    fn size(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).values.len()
    }
    fn snapshot(&self) -> SampleSnapshot {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        SampleSnapshot::new(s.count, s.values.clone())
    }
    fn std_dev(&self) -> f64 {
        sample_std_dev(&self.state.lock().unwrap_or_else(|e| e.into_inner()).values)
    }
    fn sum(&self) -> i64 {
        sample_sum(&self.state.lock().unwrap_or_else(|e| e.into_inner()).values)
    }
    fn update(&self, v: i64) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.count += 1;
        if s.values.len() < self.reservoir_size {
            s.values.push(v);
        } else {
            let r = crate::rand_int63n(s.count);
            if r < s.values.len() as i64 {
                s.values[r as usize] = v;
            }
        }
    }
    fn values(&self) -> Vec<i64> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).values.clone()
    }
    fn variance(&self) -> f64 {
        sample_variance(&self.state.lock().unwrap_or_else(|e| e.into_inner()).values)
    }
}

/// Go `ResettingSample`: a sample whose snapshot also clears it.
pub struct ResettingSampleWrapper(pub Arc<dyn Sample>);

/// Go `ResettingSample`.
pub fn resetting_sample(sample: Arc<dyn Sample>) -> Arc<dyn Sample> {
    Arc::new(ResettingSampleWrapper(sample))
}

impl Sample for ResettingSampleWrapper {
    fn clear(&self) {
        self.0.clear()
    }
    fn count(&self) -> i64 {
        self.0.count()
    }
    fn max(&self) -> i64 {
        self.0.max()
    }
    fn mean(&self) -> f64 {
        self.0.mean()
    }
    fn min(&self) -> i64 {
        self.0.min()
    }
    fn percentile(&self, p: f64) -> f64 {
        self.0.percentile(p)
    }
    fn percentiles(&self, ps: &[f64]) -> Vec<f64> {
        self.0.percentiles(ps)
    }
    fn size(&self) -> usize {
        self.0.size()
    }
    fn snapshot(&self) -> SampleSnapshot {
        let s = self.0.snapshot();
        self.0.clear();
        s
    }
    fn std_dev(&self) -> f64 {
        self.0.std_dev()
    }
    fn sum(&self) -> i64 {
        self.0.sum()
    }
    fn update(&self, v: i64) {
        self.0.update(v)
    }
    fn values(&self) -> Vec<i64> {
        self.0.values()
    }
    fn variance(&self) -> f64 {
        self.0.variance()
    }
}
