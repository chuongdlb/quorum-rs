//! Port of `p2p/discover/ntp.go`: NTP time drift detection via the SNTP protocol.

use std::net::{ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const NTP_POOL: &str = "pool.ntp.org"; // ntpPool is the NTP server to query for the current time
pub(crate) const NTP_CHECKS: usize = 3; // Number of measurements to do against the NTP server
pub(crate) const DRIFT_THRESHOLD_SECS: i64 = 10;

/// Go `checkClockDrift`: queries an NTP server for clock drifts and warns the user if one
/// large enough is detected. Blocking; run it on a blocking thread.
pub(crate) fn check_clock_drift() {
    let drift = match sntp_drift(NTP_CHECKS) {
        Ok(d) => d,
        Err(_) => return,
    };
    if drift < -(DRIFT_THRESHOLD_SECS as i128 * 1_000_000_000) || drift > DRIFT_THRESHOLD_SECS as i128 * 1_000_000_000 {
        crate::log::warn_v(&format!("System clock seems off by {}ns, which can prevent network connectivity", drift), &[]);
        crate::log::warn_v("Please enable network time synchronisation in system settings.", &[]);
    } else {
        crate::log::debug_v("NTP sanity check done", &[("drift", (format!("{drift}ns")).into())]);
    }
}

/// Go `sntpDrift`: does a naive time resolution against an NTP server and returns the
/// measured drift (nanoseconds). This method uses the simple version of NTP. It's not precise
/// but should be fine for these purposes.
pub(crate) fn sntp_drift(measurements: usize) -> std::io::Result<i128> {
    // Resolve the address of the NTP server
    let addr = (NTP_POOL, 123).to_socket_addrs()?.next().ok_or_else(|| std::io::Error::other("no address"))?;
    // Construct the time request (empty package with only 2 fields set): Bits 3-5: Protocol
    // version, 3; Bits 6-8: Mode of operation, client, 3
    let mut request = [0u8; 48];
    request[0] = 3 << 3 | 3;

    // Execute each of the measurements
    let mut drifts: Vec<i128> = Vec::new();
    for _ in 0..measurements + 2 {
        // Dial the NTP server and send the time retrieval request
        let conn = UdpSocket::bind("0.0.0.0:0")?;
        conn.connect(addr)?;
        let sent = Instant::now();
        let sent_wall = SystemTime::now();
        conn.send(&request)?;

        // Retrieve the reply and calculate the elapsed time
        conn.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut reply = [0u8; 48];
        conn.recv(&mut reply)?;
        let elapsed = sent.elapsed();

        let sec = u64::from(reply[43]) | u64::from(reply[42]) << 8 | u64::from(reply[41]) << 16 | u64::from(reply[40]) << 24;
        let frac = u64::from(reply[47]) | u64::from(reply[46]) << 8 | u64::from(reply[45]) << 16 | u64::from(reply[44]) << 24;

        // Calculate the drift based on an assumed answer time of RRT/2
        let nanosec = sec as i128 * 1_000_000_000 + ((frac as i128 * 1_000_000_000) >> 32);
        // seconds between 1900-01-01 and 1970-01-01
        let t_unix_ns = nanosec - 2_208_988_800i128 * 1_000_000_000;
        let sent_ns = sent_wall.duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as i128).unwrap_or(0);
        drifts.push(sent_ns - t_unix_ns + elapsed.as_nanos() as i128 / 2);
    }
    // Calculate average drift (drop two extremities to avoid outliers)
    drifts.sort();
    let mut drift = 0i128;
    for d in &drifts[1..drifts.len() - 1] {
        drift += *d;
    }
    Ok(drift / measurements as i128)
}
