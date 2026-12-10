//! The profiling and metrics flags: `internal/debug/flags.go` (`Setup`: pprof server, profile
//! rates, CPU profile and trace files) and `cmd/utils/flags.go` `SetupMetrics`
//! (`--metrics.influxdb*`, `--metrics.addr`/`--metrics.port`), with `cmd/geth` `prepare`'s
//! `CollectProcessMetrics`.
//!
//! The pprof HTTP server serves `/debug/metrics` and `/debug/metrics/prometheus` (what
//! Prometheus scrapes on `--pprof.port`) from the default metrics registry, as Go's server does
//! when `--metrics.addr` is not given. The pprof pages themselves (`/debug/pprof/*`, `/memsize`)
//! are Go-runtime profilers that this node does not have: they answer 404. The CPU profile, the
//! execution trace and the memory/block profile rates are accepted and have no effect (one
//! warning names them).

use crate::flags::Flags;
use quorum_metrics::exp;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

/// Go `debug.Setup` (the part after logging): the profiling flags.
pub fn setup_debug(f: &Flags) -> Result<(), String> {
    let mut ignored = Vec::new();
    if f.pprof_memprofilerate.is_some() || f.memprofilerate.is_some() {
        ignored.push("--pprof.memprofilerate");
    }
    if f.pprof_blockprofilerate.is_some() || f.blockprofilerate.is_some() {
        ignored.push("--pprof.blockprofilerate");
    }
    if f.pprof_cpuprofile.as_deref().map_or(false, |s| !s.is_empty()) || f.cpuprofile.as_deref().map_or(false, |s| !s.is_empty()) {
        ignored.push("--pprof.cpuprofile");
    }
    if f.trace.as_deref().map_or(false, |s| !s.is_empty()) {
        ignored.push("--trace");
    }
    if !ignored.is_empty() {
        log::warn!("Ignoring flags that are not supported by this node: {}", ignored.join(", "));
    }
    // pprof server
    if f.pprof.unwrap_or(false) {
        let host = f.pprof_addr.clone().unwrap_or_else(|| "127.0.0.1".into());
        let port = f.pprof_port.unwrap_or(6060);
        let address = format!("{host}:{port}");
        // `StartPProf(address, !ctx.GlobalIsSet("metrics.addr"))`
        start_pprof(&address, f.metrics_addr.is_none());
    }
    Ok(())
}

/// Go `debug.StartPProf`.
fn start_pprof(address: &str, with_metrics: bool) {
    log::info!("Starting pprof server addr=http://{}/debug/pprof", address);
    let listener = match TcpListener::bind(address) {
        Ok(l) => l,
        Err(e) => {
            // Go: `http.ListenAndServe` fails in the goroutine, which logs and carries on
            log::error!("Failure in running pprof server err={}", e);
            return;
        }
    };
    let reg: Arc<dyn quorum_metrics::Registry> = quorum_metrics::default_registry().clone();
    let _ = std::thread::Builder::new().name("pprof-http".into()).spawn(move || {
        for conn in listener.incoming().flatten() {
            let reg = reg.clone();
            let _ = std::thread::spawn(move || serve_one(conn, reg, with_metrics));
        }
    });
}

fn serve_one(mut stream: std::net::TcpStream, reg: Arc<dyn quorum_metrics::Registry>, with_metrics: bool) {
    let Ok(clone) = stream.try_clone() else { return };
    let mut reader = BufReader::new(clone);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
            break;
        }
    }
    let target = line.split_whitespace().nth(1).unwrap_or("/");
    let path = target.split('?').next().unwrap_or(target);
    let resp = if with_metrics && (path == "/debug/metrics" || path == "/debug/metrics/prometheus") {
        exp::route(path, &*reg)
    } else {
        exp::Response { status: 404, content_type: "text/plain; charset=utf-8", body: b"404 page not found\n".to_vec() }
    };
    let text = if resp.status == 200 { "OK" } else { "Not Found" };
    let head = format!("HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", resp.status, text, resp.content_type, resp.body.len());
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&resp.body);
}

/// Go `utils.SetupMetrics` and `go metrics.CollectProcessMetrics(3 * time.Second)` of `prepare`.
pub fn setup_metrics(f: &Flags) {
    if quorum_metrics::enabled() {
        if f.metrics_influxdb.unwrap_or(false) {
            let tags = split_tags(f.metrics_influxdb_tags.as_deref().unwrap_or("host=localhost"));
            log::info!("Enabling metrics export to InfluxDB");
            let (endpoint, database) = (f.metrics_influxdb_endpoint.clone().unwrap_or_else(|| "http://localhost:8086".into()), f.metrics_influxdb_database.clone().unwrap_or_else(|| "geth".into()));
            let (user, pass) = (f.metrics_influxdb_username.clone().unwrap_or_else(|| "test".into()), f.metrics_influxdb_password.clone().unwrap_or_else(|| "test".into()));
            let reg: Arc<dyn quorum_metrics::Registry> = quorum_metrics::default_registry().clone();
            let _ = std::thread::Builder::new().name("influxdb".into()).spawn(move || {
                quorum_metrics::influxdb::influxdb_with_tags(reg, Duration::from_secs(10), &endpoint, &database, &user, &pass, "geth.", tags);
            });
        }
        if let Some(host) = &f.metrics_addr {
            let address = format!("{}:{}", host, f.metrics_port.unwrap_or(6060));
            log::info!("Enabling stand-alone metrics HTTP endpoint address={}", address);
            if let Err(e) = exp::setup(&address) {
                log::error!("Failure in running metrics server err={}", e);
            }
        }
    }
    // Start system runtime metrics collection
    let _ = std::thread::Builder::new().name("process-metrics".into()).spawn(|| quorum_metrics::collect_process_metrics(Duration::from_secs(3)));
}

/// Go `utils.SplitTagsFlag`.
pub fn split_tags(flag: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for t in flag.split(',') {
        if t.is_empty() {
            continue;
        }
        let kv: Vec<&str> = t.split('=').collect();
        if kv.len() == 2 {
            m.insert(kv[0].to_string(), kv[1].to_string());
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_split_like_go() {
        let m = split_tags("host=localhost,a=b,bad,c=d=e,");
        assert_eq!(m.len(), 2);
        assert_eq!(m["host"], "localhost");
        assert_eq!(m["a"], "b");
    }
}
