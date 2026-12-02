//! Port of `common/size.go` (`StorageSize`) and `common/format.go` (`PrettyDuration`,
//! `PrettyAge`) producing identical strings.

use crate::duration::Duration;
use num_bigint::BigUint;
use num_traits::{One, Zero};
use std::fmt;
use std::time::SystemTime;

/// Go `fmt.Sprintf("%.<prec>f", x)`: correctly rounded (round half to even on the exact
/// binary value), `NaN`/`+Inf`/`-Inf` spelled like Go, `-0.00` for negative zero.
pub fn go_format_fixed(x: f64, prec: usize) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "+Inf".to_string() } else { "-Inf".to_string() };
    }
    let bits = x.to_bits();
    let neg = bits >> 63 != 0;
    let exp = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    let (mant, e2) = if exp == 0 { (frac, -1074i32) } else { (frac | (1u64 << 52), exp - 1075) };
    // value * 10^prec = mant * 10^prec * 2^e2
    let scaled = BigUint::from(mant) * BigUint::from(10u32).pow(prec as u32);
    let q = if e2 >= 0 {
        scaled << (e2 as usize)
    } else {
        let sh = (-e2) as usize;
        let q = &scaled >> sh;
        let rem = &scaled - (&q << sh);
        let half = BigUint::one() << (sh - 1);
        match rem.cmp(&half) {
            std::cmp::Ordering::Greater => q + 1u32,
            std::cmp::Ordering::Equal if (&q & BigUint::one()) == BigUint::one() => q + 1u32,
            _ => q,
        }
    };
    let mut digits = if q.is_zero() { "0".to_string() } else { q.to_string() };
    if digits.len() <= prec {
        digits = format!("{}{}", "0".repeat(prec + 1 - digits.len()), digits);
    }
    let (int, frac) = digits.split_at(digits.len() - prec);
    let mut out = String::with_capacity(digits.len() + 2);
    if neg {
        out.push('-');
    }
    out.push_str(int);
    if prec > 0 {
        out.push('.');
        out.push_str(frac);
    }
    out
}

/// Go `common.StorageSize`: a float64 byte count that prints in binary units.
#[derive(Clone, Copy, PartialEq, PartialOrd, Debug, Default)]
pub struct StorageSize(pub f64);

impl StorageSize {
    fn unit(self) -> (f64, &'static str) {
        let s = self.0;
        if s > 1099511627776.0 {
            (1099511627776.0, "TiB")
        } else if s > 1073741824.0 {
            (1073741824.0, "GiB")
        } else if s > 1048576.0 {
            (1048576.0, "MiB")
        } else if s > 1024.0 {
            (1024.0, "KiB")
        } else {
            (1.0, "B")
        }
    }

    /// Go `TerminalString`: like `String` without the space before the unit.
    pub fn terminal_string(&self) -> String {
        let (div, unit) = self.unit();
        format!("{}{}", go_format_fixed(self.0 / div, 2), unit)
    }
}

impl fmt::Display for StorageSize {
    /// Go `String`: e.g. `2.27 MiB`, `12.00 B`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (div, unit) = self.unit();
        write!(f, "{} {}", go_format_fixed(self.0 / div, 2), unit)
    }
}

/// Go `common.PrettyDuration`: a duration printed with at most three fractional digits.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub struct PrettyDuration(pub Duration);

impl fmt::Display for PrettyDuration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut label = self.0.go_string();
        // regexp `\.[0-9]+`: first match
        let b = label.as_bytes();
        let mut found = None;
        for i in 0..b.len() {
            if b[i] == b'.' && i + 1 < b.len() && b[i + 1].is_ascii_digit() {
                let mut j = i + 1;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                found = Some(label[i..j].to_string());
                break;
            }
        }
        if let Some(m) = found {
            if m.len() > 4 {
                label = label.replacen(&m, &m[..4], 1);
            }
        }
        f.write_str(&label)
    }
}

const HOUR: i64 = 3600 * 1_000_000_000;
const AGE_UNITS: [(i64, &str); 7] = [
    (12 * 30 * 24 * HOUR, "y"),
    (30 * 24 * HOUR, "mo"),
    (7 * 24 * HOUR, "w"),
    (24 * HOUR, "d"),
    (HOUR, "h"),
    (60 * 1_000_000_000, "m"),
    (1_000_000_000, "s"),
];

/// The body of Go `PrettyAge.String` for an already computed `time.Since(t)`: up to three
/// components of the age (`1y2mo3w`). Differences below one second print `0`. Note the
/// comparisons are strict (`diff > unit`), exactly like Go.
pub fn pretty_age_string(diff: Duration) -> String {
    let mut diff = diff.0;
    if diff < 1_000_000_000 {
        return "0".to_string();
    }
    let (mut result, mut prec) = (String::new(), 0);
    for (size, symbol) in AGE_UNITS {
        if diff > size {
            result.push_str(&format!("{}{}", diff / size, symbol));
            diff %= size;
            prec += 1;
            if prec >= 3 {
                break;
            }
        }
    }
    result
}

/// Go `common.PrettyAge`: a point in time printed as an age (`time.Since`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PrettyAge(pub SystemTime);

impl fmt::Display for PrettyAge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let diff = match SystemTime::now().duration_since(self.0) {
            Ok(d) => Duration::from(d),
            Err(e) => -Duration::from(e.duration()),
        };
        f.write_str(&pretty_age_string(diff))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- size_test.go ----
    #[test]
    fn storage_size_string() {
        for (size, s) in [(2381273.0, "2.27 MiB"), (2192.0, "2.14 KiB"), (12.0, "12.00 B")] {
            assert_eq!(StorageSize(size).to_string(), s, "{size}");
        }
    }

    #[test]
    fn storage_size_terminal_and_edges() {
        assert_eq!(StorageSize(2381273.0).terminal_string(), "2.27MiB");
        assert_eq!(StorageSize(1024.0).to_string(), "1024.00 B"); // strict comparison
        assert_eq!(StorageSize(1152.0).to_string(), "1.12 KiB"); // round half to even
        assert_eq!(StorageSize(f64::NAN).to_string(), "NaN B");
        assert_eq!(StorageSize(f64::INFINITY).to_string(), "+Inf TiB");
        assert_eq!(StorageSize(-0.0).to_string(), "-0.00 B");
        assert_eq!(StorageSize(-5.0).to_string(), "-5.00 B");
    }

    #[test]
    fn pretty_duration_and_age_basics() {
        assert_eq!(PrettyDuration(Duration(1_234_567_890)).to_string(), "1.234s");
        assert_eq!(PrettyDuration(Duration(1_500_000_000)).to_string(), "1.5s");
        assert_eq!(PrettyDuration(Duration(2 * 3600 * 1_000_000_000)).to_string(), "2h0m0s");
        // strict comparison: exactly one hour is reported as 60 minutes
        assert_eq!(pretty_age_string(Duration(HOUR)), "60m");
        assert_eq!(pretty_age_string(Duration(HOUR + 1)), "1h");
        assert_eq!(pretty_age_string(Duration(999_999_999)), "0");
        assert_eq!(pretty_age_string(Duration(1_000_000_000)), "");
        let now = PrettyAge(SystemTime::now() - std::time::Duration::from_secs(90));
        assert_eq!(now.to_string(), "1m30s");
    }

    // ---- differential vectors from Go ----

    fn data() -> serde_json::Value {
        serde_json::from_str(include_str!("../tests/data/format.json")).unwrap()
    }

    #[test]
    fn go_differential_storage_size() {
        let d = data();
        let sizes = d["sizes"].as_array().unwrap();
        assert!(sizes.len() > 4000);
        for c in sizes {
            let x = f64::from_bits(u64::from_str_radix(c["bits"].as_str().unwrap(), 16).unwrap());
            assert_eq!(StorageSize(x).to_string(), c["s"].as_str().unwrap(), "String({x:e})");
            assert_eq!(StorageSize(x).terminal_string(), c["t"].as_str().unwrap(), "TerminalString({x:e})");
        }
    }

    #[test]
    fn go_differential_pretty_duration() {
        let d = data();
        let cases = d["pretty_duration"].as_array().unwrap();
        assert!(cases.len() > 3000);
        for c in cases {
            let ns: i64 = c["ns"].as_str().unwrap().parse().unwrap();
            assert_eq!(PrettyDuration(Duration(ns)).to_string(), c["s"].as_str().unwrap(), "{ns}");
        }
    }

    #[test]
    fn go_differential_pretty_age() {
        let d = data();
        let cases = d["pretty_age"].as_array().unwrap();
        assert!(cases.len() > 3000);
        for c in cases {
            let ns: i64 = c["ns"].as_str().unwrap().parse().unwrap();
            assert_eq!(pretty_age_string(Duration(ns)), c["s"].as_str().unwrap(), "{ns}");
        }
    }
}
