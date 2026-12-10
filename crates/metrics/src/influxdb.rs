//! Port of `metrics/influxdb/influxdb.go` plus the parts of the InfluxDB 1.x Go client it
//! uses (`client.Write` line protocol, `Ping`). HTTPS endpoints are not supported (gap).

use crate::gofmt::format_f_shortest;
use crate::registry::{Metric, Registry};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A field value (`int64` or `float64`, the only types the reporter produces).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field {
    Int(i64),
    Float(f64),
}

/// A `client.Point`.
#[derive(Clone, Debug)]
pub struct Point {
    pub measurement: String,
    pub tags: BTreeMap<String, String>,
    pub fields: BTreeMap<String, Field>,
    /// Unix time in nanoseconds.
    pub time_ns: i128,
}

fn escape_with(s: &str, chars: &[char]) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if chars.contains(&c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

impl Point {
    /// `Point.MarshalString`: the line protocol form (`models.NewPoint(...).String()`).
    pub fn marshal_string(&self) -> String {
        if self.fields.is_empty() {
            return format!("# ERROR: point without fields {}", self.measurement);
        }
        for (k, v) in &self.fields {
            if let Field::Float(f) = v {
                if f.is_infinite() {
                    return format!("# ERROR: +/-Inf is an unsupported value for field {k} {}", self.measurement);
                }
                if f.is_nan() {
                    return format!("# ERROR: NaN is an unsupported value for field {k} {}", self.measurement);
                }
            }
        }
        let mut key = escape_with(&self.measurement, &[',', ' ']);
        for (k, v) in &self.tags {
            if k.is_empty() || v.is_empty() {
                continue;
            }
            key.push(',');
            key.push_str(&escape_with(k, &[',', ' ', '=']));
            key.push('=');
            key.push_str(&escape_with(v, &[',', ' ', '=']));
        }
        let fields: Vec<String> = self
            .fields
            .iter()
            .map(|(k, v)| {
                let val = match v {
                    Field::Int(i) => format!("{i}i"),
                    Field::Float(f) => format_f_shortest(*f),
                };
                format!("{}={}", escape_with(k, &[',', '"', ' ', '=']), val)
            })
            .collect();
        format!("{} {} {}", key, fields.join(","), self.time_ns)
    }
}

fn now_ns() -> i128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as i128).unwrap_or(0)
}

/// The reporter's `send` loop body: builds the points for `reg`. `cache` holds the last
/// counter values (counters are reported as deltas).
pub fn collect_points(reg: &dyn Registry, namespace: &str, tags: &BTreeMap<String, String>, cache: &mut BTreeMap<String, i64>, now_ns: i128) -> Vec<Point> {
    let mut pts = Vec::new();
    let mut metrics: Vec<(String, Metric)> = Vec::new();
    reg.each(&mut |n, m| metrics.push((n.to_string(), m.clone())));
    for (name, m) in metrics {
        let mk = |suffix: &str, fields: Vec<(&str, Field)>| Point {
            measurement: format!("{namespace}{name}.{suffix}"),
            tags: tags.clone(),
            fields: fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
            time_ns: now_ns,
        };
        match m {
            Metric::Counter(c) => {
                let v = c.count();
                let l = cache.get(&name).copied().unwrap_or(0);
                pts.push(mk("count", vec![("value", Field::Int(v.wrapping_sub(l)))]));
                cache.insert(name.clone(), v);
            }
            Metric::Gauge(g) => {
                let ms = g.snapshot();
                pts.push(mk("gauge", vec![("value", Field::Int(ms.value()))]));
            }
            Metric::GaugeFloat64(g) => {
                let ms = g.snapshot();
                pts.push(mk("gauge", vec![("value", Field::Float(ms.value()))]));
            }
            Metric::Histogram(h) => {
                let ms = h.snapshot();
                if ms.count() > 0 {
                    let ps = ms.percentiles(&[0.5, 0.75, 0.95, 0.99, 0.999, 0.9999]);
                    pts.push(mk(
                        "histogram",
                        vec![
                            ("count", Field::Int(ms.count())),
                            ("max", Field::Int(ms.max())),
                            ("mean", Field::Float(ms.mean())),
                            ("min", Field::Int(ms.min())),
                            ("stddev", Field::Float(ms.std_dev())),
                            ("variance", Field::Float(ms.variance())),
                            ("p50", Field::Float(ps[0])),
                            ("p75", Field::Float(ps[1])),
                            ("p95", Field::Float(ps[2])),
                            ("p99", Field::Float(ps[3])),
                            ("p999", Field::Float(ps[4])),
                            ("p9999", Field::Float(ps[5])),
                        ],
                    ));
                }
            }
            Metric::Meter(m) => {
                let ms = m.snapshot();
                pts.push(mk(
                    "meter",
                    vec![("count", Field::Int(ms.count())), ("m1", Field::Float(ms.rate1())), ("m5", Field::Float(ms.rate5())), ("m15", Field::Float(ms.rate15())), ("mean", Field::Float(ms.rate_mean()))],
                ));
            }
            Metric::Timer(t) => {
                let ms = t.snapshot();
                let ps = ms.percentiles(&[0.5, 0.75, 0.95, 0.99, 0.999, 0.9999]);
                pts.push(mk(
                    "timer",
                    vec![
                        ("count", Field::Int(ms.count())),
                        ("max", Field::Int(ms.max())),
                        ("mean", Field::Float(ms.mean())),
                        ("min", Field::Int(ms.min())),
                        ("stddev", Field::Float(ms.std_dev())),
                        ("variance", Field::Float(ms.variance())),
                        ("p50", Field::Float(ps[0])),
                        ("p75", Field::Float(ps[1])),
                        ("p95", Field::Float(ps[2])),
                        ("p99", Field::Float(ps[3])),
                        ("p999", Field::Float(ps[4])),
                        ("p9999", Field::Float(ps[5])),
                        ("m1", Field::Float(ms.rate1())),
                        ("m5", Field::Float(ms.rate5())),
                        ("m15", Field::Float(ms.rate15())),
                        ("meanrate", Field::Float(ms.rate_mean())),
                    ],
                ));
            }
            Metric::ResettingTimer(t) => {
                let t = t.snapshot();
                if !t.values().is_empty() {
                    let ps = t.percentiles(&[50.0, 95.0, 99.0]);
                    let val = t.values();
                    pts.push(mk(
                        "span",
                        vec![
                            ("count", Field::Int(val.len() as i64)),
                            ("max", Field::Int(val[val.len() - 1])),
                            ("mean", Field::Float(t.mean())),
                            ("min", Field::Int(val[0])),
                            ("p50", Field::Int(ps[0])),
                            ("p95", Field::Int(ps[1])),
                            ("p99", Field::Int(ps[2])),
                        ],
                    ));
                }
            }
            Metric::Healthcheck(_) => {}
        }
    }
    pts
}

/// The request body `client.Write` sends for `points`.
pub fn line_protocol(points: &[Point]) -> String {
    let mut b = String::new();
    for p in points {
        b.push_str(&p.marshal_string());
        b.push('\n');
    }
    b
}

struct Url {
    scheme: String,
    host: String,
    port: u16,
    path: String,
}

fn parse_url(s: &str) -> Result<Url, String> {
    let (scheme, rest) = s.split_once("://").ok_or_else(|| format!("parse \"{s}\": invalid URI for request"))?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, String::new()),
    };
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => (h.to_string(), p.parse::<u16>().map_err(|e| e.to_string())?),
        _ => (authority.to_string(), if scheme == "https" { 443 } else { 80 }),
    };
    Ok(Url { scheme: scheme.to_string(), host, port, path })
}

fn path_join(base: &str, elem: &str) -> String {
    // Go's path.Join cleans the result; the base is normally empty or "/".
    let joined = format!("{base}/{elem}");
    let mut parts: Vec<&str> = Vec::new();
    for seg in joined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    let p = parts.join("/");
    if base.starts_with('/') || base.is_empty() {
        format!("/{p}")
    } else {
        p
    }
}

fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for ch in input.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if ch.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if ch.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Go's `url.QueryEscape`.
fn query_escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A minimal `client.Client` (HTTP only).
pub struct Client {
    url: Url,
    username: String,
    password: String,
    timeout: Duration,
}

impl Client {
    /// `client.NewClient` (`Timeout: 10s`).
    pub fn new(url: &str, username: &str, password: &str) -> Result<Client, String> {
        let url = parse_url(url)?;
        Ok(Client { url, username: username.to_string(), password: password.to_string(), timeout: Duration::from_secs(10) })
    }

    fn request(&self, method: &str, path: &str, query: &str, content_type: Option<&str>, body: &[u8]) -> Result<(u16, Vec<u8>), String> {
        if self.url.scheme == "https" {
            return Err("https endpoints are not supported by this port".to_string());
        }
        let addr = (self.url.host.as_str(), self.url.port).to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("no address")?;
        let mut s = TcpStream::connect_timeout(&addr, self.timeout).map_err(|e| e.to_string())?;
        s.set_read_timeout(Some(self.timeout)).ok();
        s.set_write_timeout(Some(self.timeout)).ok();
        let mut head = format!("{method} {path}{} HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: InfluxDBClient\r\n", if query.is_empty() { String::new() } else { format!("?{query}") }, self.url.host, self.url.port);
        if let Some(ct) = content_type {
            head.push_str(&format!("Content-Type: {ct}\r\n"));
        }
        if !self.username.is_empty() {
            head.push_str(&format!("Authorization: Basic {}\r\n", base64(format!("{}:{}", self.username, self.password).as_bytes())));
        }
        head.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", body.len()));
        s.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
        s.write_all(body).map_err(|e| e.to_string())?;
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).map_err(|e| e.to_string())?;
        let split = resp.windows(4).position(|w| w == b"\r\n\r\n").ok_or("malformed response")?;
        let head = String::from_utf8_lossy(&resp[..split]).to_string();
        let status: u16 = head.split_whitespace().nth(1).and_then(|x| x.parse().ok()).ok_or("malformed status line")?;
        let mut body = resp[split + 4..].to_vec();
        if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
            body = dechunk(&body);
        }
        Ok((status, body))
    }

    /// `client.Write` for one batch (`db`, empty `rp`/`precision`/`consistency`).
    pub fn write(&self, database: &str, points: &[Point]) -> Result<(), String> {
        let body = line_protocol(points);
        let path = path_join(&self.url.path, "write");
        let query = format!("consistency=&db={}&precision=&rp=", query_escape(database));
        let (status, resp) = self.request("POST", &path, &query, Some(""), body.as_bytes())?;
        if status != 204 && status != 200 {
            return Err(String::from_utf8_lossy(&resp).to_string());
        }
        Ok(())
    }

    /// `client.Ping`.
    pub fn ping(&self) -> Result<(), String> {
        let path = path_join(&self.url.path, "ping");
        self.request("GET", &path, "", None, &[]).map(|_| ())
    }
}

fn dechunk(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let Some(nl) = b[i..].windows(2).position(|w| w == b"\r\n") else { break };
        let size = usize::from_str_radix(String::from_utf8_lossy(&b[i..i + nl]).trim(), 16).unwrap_or(0);
        i += nl + 2;
        if size == 0 || i + size > b.len() {
            break;
        }
        out.extend_from_slice(&b[i..i + size]);
        i += size + 2;
    }
    out
}

/// Go `InfluxDBWithTagsOnce`.
pub fn influxdb_with_tags_once(r: &dyn Registry, url: &str, database: &str, username: &str, password: &str, namespace: &str, tags: &BTreeMap<String, String>) -> Result<(), String> {
    let client = Client::new(url, username, password).map_err(|e| format!("unable to parse InfluxDB. url: {url}, err: {e}"))?;
    let mut cache = BTreeMap::new();
    let pts = collect_points(r, namespace, tags, &mut cache, now_ns());
    client.write(database, &pts).map_err(|e| format!("unable to send to InfluxDB. err: {e}"))
}

/// Go `InfluxDBWithTags`: reports every `d` forever (blocks).
pub fn influxdb_with_tags(r: Arc<dyn Registry>, d: Duration, url: &str, database: &str, username: &str, password: &str, namespace: &str, tags: BTreeMap<String, String>) {
    let mut client = match Client::new(url, username, password) {
        Ok(c) => c,
        Err(e) => {
            quorum_log::warn!("Unable to parse InfluxDB", "url" => url.to_string(), "err" => e);
            return;
        }
    };
    let mut cache = BTreeMap::new();
    let mut next_send = Instant::now() + d;
    let mut next_ping = Instant::now() + Duration::from_secs(5);
    loop {
        let now = Instant::now();
        if now >= next_send {
            next_send += d;
            let pts = collect_points(&*r, namespace, &tags, &mut cache, now_ns());
            if let Err(e) = client.write(database, &pts) {
                quorum_log::warn!("Unable to send to InfluxDB", "err" => e);
            }
        }
        if now >= next_ping {
            next_ping += Duration::from_secs(5);
            if let Err(e) = client.ping() {
                quorum_log::warn!("Got error while sending a ping to InfluxDB, trying to recreate client", "err" => e);
                match Client::new(url, username, password) {
                    Ok(c) => client = c,
                    Err(e) => quorum_log::warn!("Unable to make InfluxDB client", "err" => e),
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Go `InfluxDB` (no tags).
pub fn influxdb(r: Arc<dyn Registry>, d: Duration, url: &str, database: &str, username: &str, password: &str, namespace: &str) {
    influxdb_with_tags(r, d, url, database, username, password, namespace, BTreeMap::new())
}
