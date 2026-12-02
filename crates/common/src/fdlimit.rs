//! Port of `common/fdlimit` (Unix; Go's `fdlimit_unix.go`, `fdlimit_darwin.go`,
//! `fdlimit_bsd.go`). Windows is not supported.

use std::io;

/// macOS caps the reported maximum at `OPEN_MAX` (Go `hardlimit`).
#[cfg(target_os = "macos")]
const HARDLIMIT: u64 = 10240;

fn getrlimit() -> io::Result<libc::rlimit> {
    let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: `lim` is a valid, writable rlimit.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(lim)
}

/// Go `fdlimit.Raise`: raises the soft file descriptor limit to `max` (or the hard limit if
/// that is lower) and returns the limit actually in effect.
pub fn raise(max: u64) -> io::Result<u64> {
    let mut limit = getrlimit()?;
    limit.rlim_cur = limit.rlim_max;
    if limit.rlim_cur as u64 > max {
        limit.rlim_cur = max as libc::rlim_t;
    }
    // SAFETY: `limit` is a valid rlimit.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // macOS can silently apply further caps, so retrieve the actually set limit
    Ok(getrlimit()?.rlim_cur as u64)
}

/// Go `fdlimit.Current`: the soft limit.
pub fn current() -> io::Result<i64> {
    Ok(getrlimit()?.rlim_cur as i64)
}

/// Go `fdlimit.Maximum`: the hard limit (capped at 10240 on macOS).
pub fn maximum() -> io::Result<i64> {
    let lim = getrlimit()?;
    #[cfg(target_os = "macos")]
    {
        let m = (lim.rlim_max as u64).min(HARDLIMIT);
        return Ok(m as i64);
    }
    #[cfg(not(target_os = "macos"))]
    Ok(lim.rlim_max as i64)
}
