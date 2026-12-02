//! Helpers shared by the IBFT and QBFT engines (Go calls them inline).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use quorum_common::Hash;
use quorum_rlp::Encodable;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static CLOCK_FIXED: AtomicBool = AtomicBool::new(false);
static CLOCK_NANOS: AtomicU64 = AtomicU64::new(0);

/// Fixes the clock the engines read (`time.Now()` in Go) to `now` since the unix epoch, or
/// restores the real clock with `None`. Process wide: tests that use it must not run
/// concurrently with tests that depend on the real clock.
pub fn set_clock(now: Option<Duration>) {
    match now {
        Some(d) => {
            CLOCK_NANOS.store(d.as_nanos() as u64, Ordering::SeqCst);
            CLOCK_FIXED.store(true, Ordering::SeqCst);
        }
        None => CLOCK_FIXED.store(false, Ordering::SeqCst),
    }
}

/// `time.Now()` as the duration since the unix epoch.
pub fn clock_now() -> Duration {
    if CLOCK_FIXED.load(Ordering::SeqCst) {
        Duration::from_nanos(CLOCK_NANOS.load(Ordering::SeqCst))
    } else {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
    }
}

/// `time.Now().Unix()`.
pub fn now_unix() -> i64 {
    clock_now().as_secs() as i64
}

/// `time.Until(time.Unix(sec, 0))`, clamped at zero (Go's negative durations are meaningless to
/// every caller: they only ever sleep for the result).
pub fn time_until_unix(sec: u64) -> Duration {
    Duration::from_secs(sec).saturating_sub(clock_now())
}

/// `keccak256(rlp(v))` of an optional value, where `None` is a nil pointer (RLP empty list).
pub fn rlp_hash_opt<T: Encodable>(v: &Option<T>) -> Hash {
    match v {
        Some(v) => quorum_common::keccak256(&quorum_rlp::encode(v)),
        None => quorum_common::keccak256(&[0xc0]),
    }
}
