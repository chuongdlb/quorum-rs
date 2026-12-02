//! Helpers shared by the IBFT and QBFT engines (Go calls them inline).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use quorum_common::Hash;
use quorum_rlp::Encodable;

/// `time.Now().Unix()`.
pub fn now_unix() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

/// `time.Until(time.Unix(sec, 0))`, clamped at zero (Go's negative durations are meaningless to
/// every caller: they only ever sleep for the result).
pub fn time_until_unix(sec: u64) -> Duration {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    Duration::from_secs(sec).saturating_sub(now)
}

/// `keccak256(rlp(v))` of an optional value, where `None` is a nil pointer (RLP empty list).
pub fn rlp_hash_opt<T: Encodable>(v: &Option<T>) -> Hash {
    match v {
        Some(v) => quorum_common::keccak256(&quorum_rlp::encode(v)),
        None => quorum_common::keccak256(&[0xc0]),
    }
}
