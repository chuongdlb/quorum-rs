//! The three metrics `qbft/core/core.go` registers (`roundMeter`, `sequenceMeter`,
//! `consensusTimer`). The workspace has no metrics registry in this crate's dependencies, so
//! they are plain atomics holding what Go's meter/timer count: the number of marked events
//! (meters) and the number and total of recorded durations (timer). Like Go's metrics they are
//! process-wide.

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Instant;

/// Go `metrics.Meter` (the count part).
pub struct Meter {
    pub name: &'static str,
    count: AtomicI64,
}

impl Meter {
    const fn new(name: &'static str) -> Meter {
        Meter { name, count: AtomicI64::new(0) }
    }

    /// Go `Meter.Mark(n)`.
    pub fn mark(&self, n: i64) {
        self.count.fetch_add(n, Ordering::Relaxed);
    }

    /// Go `Meter.Count()`.
    pub fn count(&self) -> i64 {
        self.count.load(Ordering::Relaxed)
    }
}

/// Go `metrics.Timer` (count and sum of the recorded durations, in nanoseconds).
pub struct ConsensusTimer {
    pub name: &'static str,
    count: AtomicI64,
    sum_ns: AtomicI64,
}

impl ConsensusTimer {
    const fn new(name: &'static str) -> ConsensusTimer {
        ConsensusTimer { name, count: AtomicI64::new(0), sum_ns: AtomicI64::new(0) }
    }

    /// Go `Timer.UpdateSince(ts)`.
    pub fn update_since(&self, ts: Instant) {
        let d = ts.elapsed().as_nanos().min(i64::MAX as u128) as i64;
        self.count.fetch_add(1, Ordering::Relaxed);
        self.sum_ns.fetch_add(d, Ordering::Relaxed);
    }

    /// Go `Timer.Count()`.
    pub fn count(&self) -> i64 {
        self.count.load(Ordering::Relaxed)
    }

    /// Go `Timer.Sum()` (nanoseconds).
    pub fn sum(&self) -> i64 {
        self.sum_ns.load(Ordering::Relaxed)
    }
}

/// Go `roundMeter`.
pub static ROUND_METER: Meter = Meter::new("consensus/istanbul/qbft/core/round");
/// Go `sequenceMeter`.
pub static SEQUENCE_METER: Meter = Meter::new("consensus/istanbul/qbft/core/sequence");
/// Go `consensusTimer`.
pub static CONSENSUS_TIMER: ConsensusTimer = ConsensusTimer::new("consensus/istanbul/qbft/core/consensus");
