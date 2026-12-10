//! `exp.Setup`: the `/debug/metrics` expvar JSON and `/debug/metrics/prometheus` endpoints.

use quorum_metrics::*;
use std::io::{Read, Write};
use std::net::TcpStream;

fn get(addr: std::net::SocketAddr, path: &str) -> (u16, String, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    write!(s, "GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let ct = head.lines().find_map(|l| l.strip_prefix("Content-Type: ")).unwrap_or("").to_string();
    (status, ct, body.to_string())
}

#[test]
fn metrics_server_serves_expvar_and_prometheus() {
    set_enabled(true);
    let r = new_registry();
    new_registered_counter("srv/requests", Some(&*r)).inc(41);
    new_registered_gauge("srv/up", Some(&*r)).update(1);
    let addr = exp::serve("127.0.0.1:0", r.clone()).unwrap();

    let (status, ct, body) = get(addr, "/debug/metrics");
    assert_eq!(status, 200);
    assert_eq!(ct, "application/json; charset=utf-8");
    assert!(body.starts_with("{\n") && body.ends_with("\n}\n"), "{body}");
    assert!(body.contains("\"srv/requests\": 41"), "{body}");
    assert!(body.contains("\"srv/up\": 1"), "{body}");
    assert!(body.contains("\"cmdline\": ["), "{body}");
    assert!(body.contains("\"memstats\": {"), "{body}");

    let (status, ct, body) = get(addr, "/debug/metrics/prometheus");
    assert_eq!(status, 200);
    assert_eq!(ct, "text/plain");
    assert_eq!(body, "# TYPE srv_requests gauge\nsrv_requests 41\n\n# TYPE srv_up gauge\nsrv_up 1\n\n");

    let (status, _, body) = get(addr, "/nope");
    assert_eq!(status, 404);
    assert_eq!(body, "404 page not found\n");
}
