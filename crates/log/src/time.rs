//! A minimal Go `time.Time` replacement: an instant with nanosecond resolution, formatted in
//! the process-local time zone like Go's `Time.Format`.

use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Time {
    pub sec: i64,
    pub nsec: u32,
}

/// Broken-down local time.
pub(crate) struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub min: u32,
    pub sec: u32,
    /// offset from UTC in seconds
    pub offset: i32,
}

impl Time {
    pub fn now() -> Time {
        let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        Time { sec: d.as_secs() as i64, nsec: d.subsec_nanos() }
    }

    pub fn from_unix(sec: i64, nsec: u32) -> Time {
        Time { sec, nsec }
    }

    pub(crate) fn local(&self) -> Civil {
        let t: libc::time_t = self.sec as libc::time_t;
        // SAFETY: tm is plain old data and localtime_r writes only into it.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let ok = unsafe { !libc::localtime_r(&t, &mut tm).is_null() };
        if !ok {
            return civil_utc(self.sec);
        }
        Civil {
            year: tm.tm_year as i64 + 1900,
            month: tm.tm_mon as u32 + 1,
            day: tm.tm_mday as u32,
            hour: tm.tm_hour as u32,
            min: tm.tm_min as u32,
            sec: tm.tm_sec as u32,
            offset: tm.tm_gmtoff as i32,
        }
    }

    /// Go layout `01-02|15:04:05.000` (`termTimeFormat`).
    pub fn format_term(&self) -> String {
        let c = self.local();
        format!("{:02}-{:02}|{:02}:{:02}:{:02}.{:03}", c.month, c.day, c.hour, c.min, c.sec, self.nsec / 1_000_000)
    }

    /// Go layout `2006-01-02T15:04:05-0700` (`timeFormat`).
    pub fn format_logfmt(&self) -> String {
        let c = self.local();
        let (sign, off) = if c.offset < 0 { ('-', -c.offset) } else { ('+', c.offset) };
        format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}{:02}{:02}", c.year, c.month, c.day, c.hour, c.min, c.sec, sign, off / 3600, (off % 3600) / 60)
    }

    /// Go `Time.MarshalJSON`: RFC 3339 with nanoseconds, trailing zeros trimmed.
    pub fn format_rfc3339_nano(&self) -> String {
        let c = self.local();
        let mut s = format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", c.year, c.month, c.day, c.hour, c.min, c.sec);
        if self.nsec != 0 {
            let frac = format!("{:09}", self.nsec);
            s.push('.');
            s.push_str(frac.trim_end_matches('0'));
        }
        if c.offset == 0 {
            s.push('Z');
        } else {
            let (sign, off) = if c.offset < 0 { ('-', -c.offset) } else { ('+', c.offset) };
            s.push_str(&format!("{}{:02}:{:02}", sign, off / 3600, (off % 3600) / 60));
        }
        s
    }
}

fn civil_utc(secs: i64) -> Civil {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    Civil { year: if m <= 2 { y + 1 } else { y }, month: m, day: d, hour: (rem / 3600) as u32, min: ((rem % 3600) / 60) as u32, sec: (rem % 60) as u32, offset: 0 }
}
