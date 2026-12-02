//! Unit tests of `round_change_timeout` (Go `newRoundChangeTimer`'s arithmetic).

use crate::qbft_core::round_change_timeout;

const MS: i64 = 1_000_000;
const S: i64 = 1_000_000_000;

#[test]
fn test_round_change_timeout_uncapped() {
    // maxRequestTimeout == 0: baseTimeout * int64(2^round)
    assert_eq!(round_change_timeout(10_000, 0, 0).timeout, 10_000 * MS);
    assert_eq!(round_change_timeout(10_000, 0, 1).timeout, 20_000 * MS);
    assert_eq!(round_change_timeout(10_000, 0, 3).timeout, 80_000 * MS);
    assert_eq!(round_change_timeout(1, 0, 62).timeout, MS.wrapping_mul(1i64 << 62));
    // float64(2^63) -> int64 is math.MinInt64 on amd64: MinInt64 * base wraps
    assert_eq!(round_change_timeout(1, 0, 63).timeout, MS.wrapping_mul(i64::MIN));
    assert_eq!(round_change_timeout(1, 0, 200).timeout, MS.wrapping_mul(i64::MIN));
}

#[test]
fn test_round_change_timeout_capped() {
    // doubles per round up to the cap
    assert_eq!(round_change_timeout(10_000, 30, 0).timeout, 10 * S);
    assert_eq!(round_change_timeout(10_000, 30, 1).timeout, 20 * S);
    assert_eq!(round_change_timeout(10_000, 30, 2).timeout, 30 * S);
    assert_eq!(round_change_timeout(10_000, 30, 3).timeout, 30 * S);
    assert_eq!(round_change_timeout(10_000, 30, 1_000_000).timeout, 30 * S);
    // a base timeout above the cap is only reduced once it doubles
    assert_eq!(round_change_timeout(60_000, 30, 0).timeout, 60 * S);
    assert_eq!(round_change_timeout(60_000, 30, 1).timeout, 30 * S);
    // overflow of the doubling is detected (timeout < base) and replaced by the cap
    let r = round_change_timeout(4_000_000_000, 4_000_000_000, 60);
    assert!(r.timeout > 0);
}
