//! Go `time.Duration` semantics: a signed 64-bit count of nanoseconds with Go's
//! `Duration.String()` formatting. Used by `mclock` and `format`.

use std::fmt;
use std::ops::{Add, Div, Mul, Neg, Rem, Sub};

/// Go `time.Duration`: an `int64` nanosecond count.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Debug)]
pub struct Duration(pub i64);

impl Duration {
    pub const NANOSECOND: Duration = Duration(1);
    pub const MICROSECOND: Duration = Duration(1_000);
    pub const MILLISECOND: Duration = Duration(1_000_000);
    pub const SECOND: Duration = Duration(1_000_000_000);
    pub const MINUTE: Duration = Duration(60 * 1_000_000_000);
    pub const HOUR: Duration = Duration(3600 * 1_000_000_000);
    pub const ZERO: Duration = Duration(0);

    pub const fn nanoseconds(self) -> i64 {
        self.0
    }
    pub const fn microseconds(self) -> i64 {
        self.0 / 1_000
    }
    pub const fn milliseconds(self) -> i64 {
        self.0 / 1_000_000
    }
    /// Go `Seconds()`: fractional seconds.
    pub fn seconds(self) -> f64 {
        let sec = self.0 / 1_000_000_000;
        let nsec = self.0 % 1_000_000_000;
        sec as f64 + nsec as f64 / 1e9
    }
    /// Go `Minutes()`.
    pub fn minutes(self) -> f64 {
        let min = self.0 / (60 * 1_000_000_000);
        let nsec = self.0 % (60 * 1_000_000_000);
        min as f64 + nsec as f64 / (60.0 * 1e9)
    }
    /// Go `Hours()`.
    pub fn hours(self) -> f64 {
        let h = self.0 / (3600 * 1_000_000_000);
        let nsec = self.0 % (3600 * 1_000_000_000);
        h as f64 + nsec as f64 / (3600.0 * 1e9)
    }

    /// Converts to a `std` duration; negative durations yield `None`.
    pub fn to_std(self) -> Option<std::time::Duration> {
        u64::try_from(self.0).ok().map(std::time::Duration::from_nanos)
    }

    /// Go `Duration.String()`: e.g. `1h2m3.5s`, `1.5ms`, `100µs`, `0s`.
    pub fn go_string(self) -> String {
        let neg = self.0 < 0;
        // u = -d on uint64, so that i64::MIN works
        let mut u = if neg { (self.0 as u64).wrapping_neg() } else { self.0 as u64 };
        let mut out = String::new();
        if u < 1_000_000_000 {
            // Special case: if duration is smaller than a second, use smaller units, like 1.2ms
            let (prec, unit) = if u == 0 {
                return "0s".to_string();
            } else if u < 1_000 {
                (0, "ns")
            } else if u < 1_000_000 {
                (3, "µs")
            } else {
                (6, "ms")
            };
            fmt_frac_int(&mut out, u, prec);
            out.push_str(unit);
        } else {
            // seconds with up to 9 fractional digits
            let mut tail = String::new();
            let secs_frac = u % 1_000_000_000;
            u /= 1_000_000_000;
            // u is now integer seconds
            let mut s = format!("{}", u % 60);
            if secs_frac != 0 {
                let mut f = format!("{secs_frac:09}");
                while f.ends_with('0') {
                    f.pop();
                }
                s.push('.');
                s.push_str(&f);
            }
            tail.push_str(&s);
            tail.push('s');
            u /= 60;
            // u is now integer minutes
            if u > 0 {
                tail = format!("{}m{}", u % 60, tail);
                u /= 60;
                // u is now integer hours
                if u > 0 {
                    tail = format!("{u}h{tail}");
                }
            }
            out = tail;
        }
        if neg {
            out.insert(0, '-');
        }
        out
    }
}

/// Appends `v / 10^prec` with trailing zeros of the fraction omitted.
fn fmt_frac_int(out: &mut String, v: u64, prec: u32) {
    let p = 10u64.pow(prec);
    let int = v / p;
    let frac = v % p;
    out.push_str(&int.to_string());
    if frac != 0 {
        let mut f = format!("{:0width$}", frac, width = prec as usize);
        while f.ends_with('0') {
            f.pop();
        }
        out.push('.');
        out.push_str(&f);
    }
}

impl fmt::Display for Duration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.go_string())
    }
}

impl From<std::time::Duration> for Duration {
    fn from(d: std::time::Duration) -> Self {
        Duration(i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
    }
}

impl Add for Duration {
    type Output = Duration;
    fn add(self, o: Duration) -> Duration {
        Duration(self.0.wrapping_add(o.0))
    }
}
impl Sub for Duration {
    type Output = Duration;
    fn sub(self, o: Duration) -> Duration {
        Duration(self.0.wrapping_sub(o.0))
    }
}
impl Neg for Duration {
    type Output = Duration;
    fn neg(self) -> Duration {
        Duration(self.0.wrapping_neg())
    }
}
impl Mul<i64> for Duration {
    type Output = Duration;
    fn mul(self, o: i64) -> Duration {
        Duration(self.0.wrapping_mul(o))
    }
}
impl Mul<Duration> for i64 {
    type Output = Duration;
    fn mul(self, o: Duration) -> Duration {
        Duration(self.wrapping_mul(o.0))
    }
}
/// Duration / Duration is an integer count like Go's `d / unit` on `time.Duration`
/// (truncated toward zero).
impl Div<Duration> for Duration {
    type Output = i64;
    fn div(self, o: Duration) -> i64 {
        self.0 / o.0
    }
}
impl Div<i64> for Duration {
    type Output = Duration;
    fn div(self, o: i64) -> Duration {
        Duration(self.0 / o)
    }
}
impl Rem for Duration {
    type Output = Duration;
    fn rem(self, o: Duration) -> Duration {
        Duration(self.0 % o.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_string_vectors() {
        // vectors from Go's time_test.go TestDurationString
        let cases: &[(i64, &str)] = &[
            (0, "0s"),
            (1, "1ns"),
            (1100, "1.1µs"),
            (2_200_000, "2.2ms"),
            (3_300_000_000, "3.3s"),
            (4 * 60_000_000_000 + 5_000_000_000, "4m5s"),
            (4 * 60_000_000_000 + 5_001_000_000, "4m5.001s"),
            (5 * 3600_000_000_000 + 6 * 60_000_000_000 + 7_001_000_000, "5h6m7.001s"),
            (8 * 60_000_000_000 + 1, "8m0.000000001s"),
            (i64::MAX, "2562047h47m16.854775807s"),
            (i64::MIN, "-2562047h47m16.854775808s"),
        ];
        for (d, want) in cases {
            assert_eq!(Duration(*d).to_string(), *want, "{d}");
        }
        assert_eq!(Duration(-1_500_000).to_string(), "-1.5ms");
        assert_eq!(Duration(3600 * 1_000_000_000).to_string(), "1h0m0s");
        assert_eq!(Duration(60 * 1_000_000_000).to_string(), "1m0s");
    }

    #[test]
    fn go_differential_string() {
        let all: serde_json::Value = serde_json::from_str(include_str!("../tests/data/mclock.json")).unwrap();
        let durs = all["durations"].as_array().unwrap();
        assert!(durs.len() > 3000);
        for d in durs {
            let ns: i64 = d["ns"].as_str().unwrap().parse().unwrap();
            assert_eq!(Duration(ns).to_string(), d["s"].as_str().unwrap(), "{ns}");
        }
    }
}
