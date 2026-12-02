//! The subset of Go `net/url` (go1.20) that GoQuorum's node URL handling depends on:
//! `Parse`, `URL.String`, `Hostname`, `Port`, `Query` and the escaping rules, with the same
//! accept/reject set and error strings.

use std::collections::HashMap;
use std::fmt;

/// Go `*url.Error` / plain errors returned by `url.Parse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Path,
    PathSegment,
    Host,
    Zone,
    UserPassword,
    QueryComponent,
    Fragment,
}

fn should_escape(c: u8, mode: Mode) -> bool {
    if c.is_ascii_alphanumeric() {
        return false;
    }
    if mode == Mode::Host || mode == Mode::Zone {
        match c {
            b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'=' | b':' | b'[' | b']'
            | b'<' | b'>' | b'"' => return false,
            _ => {}
        }
    }
    match c {
        b'-' | b'_' | b'.' | b'~' => return false,
        b'$' | b'&' | b'+' | b',' | b'/' | b':' | b';' | b'=' | b'?' | b'@' => match mode {
            Mode::Path => return c == b'?',
            Mode::PathSegment => return c == b'/' || c == b';' || c == b',' || c == b'?',
            Mode::UserPassword => return c == b'@' || c == b'/' || c == b'?' || c == b':',
            Mode::QueryComponent => return true,
            Mode::Fragment => return false,
            _ => {}
        },
        _ => {}
    }
    if mode == Mode::Fragment && matches!(c, b'!' | b'(' | b')' | b'*') {
        return false;
    }
    true
}

fn ishex(c: u8) -> bool {
    c.is_ascii_hexdigit()
}

fn unhex(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => 0,
    }
}

fn go_quote_bytes(b: &[u8]) -> String {
    quorum_common::math::go_quote(&String::from_utf8_lossy(b))
}

fn unescape(s: &str, mode: Mode) -> Result<String, Error> {
    let b = s.as_bytes();
    let mut n = 0;
    let mut has_plus = false;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                n += 1;
                if i + 2 >= b.len() || !ishex(b[i + 1]) || !ishex(b[i + 2]) {
                    let mut rest = &b[i..];
                    if rest.len() > 3 {
                        rest = &rest[..3];
                    }
                    return Err(Error(format!("invalid URL escape {}", go_quote_bytes(rest))));
                }
                if mode == Mode::Host && unhex(b[i + 1]) < 8 && &b[i..i + 3] != b"%25" {
                    return Err(Error(format!("invalid URL escape {}", go_quote_bytes(&b[i..i + 3]))));
                }
                if mode == Mode::Zone {
                    let v = unhex(b[i + 1]) << 4 | unhex(b[i + 2]);
                    if &b[i..i + 3] != b"%25" && v != b' ' && should_escape(v, Mode::Host) {
                        return Err(Error(format!("invalid URL escape {}", go_quote_bytes(&b[i..i + 3]))));
                    }
                }
                i += 3;
            }
            b'+' => {
                has_plus = mode == Mode::QueryComponent;
                i += 1;
            }
            c => {
                if (mode == Mode::Host || mode == Mode::Zone) && c < 0x80 && should_escape(c, mode) {
                    return Err(Error(format!("invalid character {} in host name", go_quote_bytes(&b[i..i + 1]))));
                }
                i += 1;
            }
        }
    }
    if n == 0 && !has_plus {
        return Ok(s.to_string());
    }
    let mut t = Vec::with_capacity(b.len() - 2 * n);
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                t.push(unhex(b[i + 1]) << 4 | unhex(b[i + 2]));
                i += 3;
            }
            b'+' => {
                t.push(if mode == Mode::QueryComponent { b' ' } else { b'+' });
                i += 1;
            }
            c => {
                t.push(c);
                i += 1;
            }
        }
    }
    // Go strings are byte strings; invalid UTF-8 is not representable here.
    Ok(String::from_utf8_lossy(&t).into_owned())
}

/// Go `url.QueryUnescape`.
pub fn query_unescape(s: &str) -> Result<String, Error> {
    unescape(s, Mode::QueryComponent)
}

fn escape(s: &str, mode: Mode) -> String {
    const UPPER: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &c in s.as_bytes() {
        if should_escape(c, mode) {
            if c == b' ' && mode == Mode::QueryComponent {
                out.push('+');
            } else {
                out.push('%');
                out.push(UPPER[(c >> 4) as usize] as char);
                out.push(UPPER[(c & 15) as usize] as char);
            }
        } else {
            out.push(c as char);
        }
    }
    // multi-byte characters are escaped byte-wise above and pushed as Latin-1 only when not
    // escaped, which cannot happen for bytes >= 0x80 (shouldEscape is true for them).
    out
}

/// Go `*url.Userinfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Userinfo {
    pub username: String,
    pub password: Option<String>,
}

impl Userinfo {
    /// Go `url.User`.
    pub fn user(name: &str) -> Userinfo {
        Userinfo { username: name.to_string(), password: None }
    }
}

impl fmt::Display for Userinfo {
    /// Go `Userinfo.String`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&escape(&self.username, Mode::UserPassword))?;
        if let Some(p) = &self.password {
            write!(f, ":{}", escape(p, Mode::UserPassword))?;
        }
        Ok(())
    }
}

/// Go `url.URL` (the fields the p2p code uses).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Url {
    pub scheme: String,
    pub opaque: String,
    pub user: Option<Userinfo>,
    pub host: String,
    pub path: String,
    /// Go `RawPath`: the encoded path hint, set when it differs from the default encoding.
    pub raw_path: String,
    pub raw_query: String,
    pub force_query: bool,
    pub omit_host: bool,
    pub fragment: String,
}

fn get_scheme(raw: &str) -> Result<(String, String), Error> {
    let b = raw.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'a'..=b'z' | b'A'..=b'Z' => {}
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                if i == 0 {
                    return Ok((String::new(), raw.to_string()));
                }
            }
            b':' => {
                if i == 0 {
                    return Err(Error("missing protocol scheme".into()));
                }
                return Ok((raw[..i].to_string(), raw[i + 1..].to_string()));
            }
            _ => return Ok((String::new(), raw.to_string())),
        }
    }
    Ok((String::new(), raw.to_string()))
}

fn valid_optional_port(port: &str) -> bool {
    if port.is_empty() {
        return true;
    }
    let b = port.as_bytes();
    if b[0] != b':' {
        return false;
    }
    b[1..].iter().all(|c| c.is_ascii_digit())
}

fn parse_host(host: &str) -> Result<String, Error> {
    if host.starts_with('[') {
        let i = match host.rfind(']') {
            Some(i) => i,
            None => return Err(Error("missing ']' in host".into())),
        };
        let colon_port = &host[i + 1..];
        if !valid_optional_port(colon_port) {
            return Err(Error(format!("invalid port {} after host", quorum_common::math::go_quote(colon_port))));
        }
        if let Some(zone) = host[..i].find("%25") {
            let host1 = unescape(&host[..zone], Mode::Host)?;
            let host2 = unescape(&host[zone..i], Mode::Zone)?;
            let host3 = unescape(&host[i..], Mode::Host)?;
            return Ok(host1 + &host2 + &host3);
        }
    } else if let Some(i) = host.rfind(':') {
        let colon_port = &host[i..];
        if !valid_optional_port(colon_port) {
            return Err(Error(format!("invalid port {} after host", quorum_common::math::go_quote(colon_port))));
        }
    }
    unescape(host, Mode::Host)
}

fn valid_userinfo(s: &str) -> bool {
    s.bytes().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                b'-' | b'.' | b'_' | b':' | b'~' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';'
                    | b'=' | b'%' | b'@'
            )
    })
}

fn parse_authority(authority: &str) -> Result<(Option<Userinfo>, String), Error> {
    let i = authority.rfind('@');
    let host = match i {
        None => parse_host(authority)?,
        Some(i) => parse_host(&authority[i + 1..])?,
    };
    let i = match i {
        None => return Ok((None, host)),
        Some(i) => i,
    };
    let userinfo = &authority[..i];
    if !valid_userinfo(userinfo) {
        return Err(Error("net/url: invalid userinfo".into()));
    }
    let user = match userinfo.split_once(':') {
        None => Userinfo { username: unescape(userinfo, Mode::UserPassword)?, password: None },
        Some((u, p)) => Userinfo {
            username: unescape(u, Mode::UserPassword)?,
            password: Some(unescape(p, Mode::UserPassword)?),
        },
    };
    Ok((Some(user), host))
}

fn parse_inner(raw: &str) -> Result<Url, Error> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(Error("net/url: invalid control character in URL".into()));
    }
    let mut url = Url::default();
    if raw == "*" {
        url.path = "*".into();
        return Ok(url);
    }
    let (scheme, mut rest) = get_scheme(raw)?;
    url.scheme = scheme.to_lowercase();
    if rest.ends_with('?') && rest.matches('?').count() == 1 {
        url.force_query = true;
        rest.pop();
    } else if let Some((r, q)) = rest.split_once('?') {
        url.raw_query = q.to_string();
        rest = r.to_string();
    }
    if !rest.starts_with('/') {
        if !url.scheme.is_empty() {
            // rootless paths are opaque
            url.opaque = rest;
            return Ok(url);
        }
        // Go: a segment containing a colon before the first slash is rejected
        let seg = rest.split('/').next().unwrap_or("");
        if seg.contains(':') {
            return Err(Error("first path segment in URL cannot contain colon".into()));
        }
    }
    if (!url.scheme.is_empty() || !rest.starts_with("///")) && rest.starts_with("//") {
        let mut authority = rest[2..].to_string();
        rest = String::new();
        if let Some(i) = authority.find('/') {
            rest = authority[i..].to_string();
            authority.truncate(i);
        }
        let (user, host) = parse_authority(&authority)?;
        url.user = user;
        url.host = host;
    } else if !url.scheme.is_empty() && rest.starts_with('/') {
        url.omit_host = true;
    }
    url.path = unescape(&rest, Mode::Path)?;
    // Go `setPath`
    url.raw_path = if rest == escape(&url.path, Mode::Path) { String::new() } else { rest.clone() };
    Ok(url)
}

/// Go `url.Parse`. Errors are formatted like `*url.Error`: `parse "<url>": <err>`.
pub fn parse(raw: &str) -> Result<Url, Error> {
    let (u, frag) = match raw.split_once('#') {
        Some((u, f)) => (u, f),
        None => (raw, ""),
    };
    let mut url = parse_inner(u).map_err(|e| Error(format!("parse {}: {}", quorum_common::math::go_quote(u), e.0)))?;
    if !frag.is_empty() {
        url.fragment = unescape(frag, Mode::Fragment)
            .map_err(|e| Error(format!("parse {}: {}", quorum_common::math::go_quote(raw), e.0)))?;
    }
    Ok(url)
}

fn split_host_port(host_port: &str) -> (String, String) {
    let mut host = host_port.to_string();
    let mut port = String::new();
    if let Some(colon) = host.rfind(':') {
        if valid_optional_port(&host[colon..]) {
            port = host[colon + 1..].to_string();
            host.truncate(colon);
        }
    }
    if host.starts_with('[') && host.ends_with(']') {
        host = host[1..host.len() - 1].to_string();
    }
    (host, port)
}

fn valid_encoded(s: &str, mode: Mode) -> bool {
    s.bytes().all(|c| match c {
        b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'=' | b':' | b'@' | b'[' | b']' | b'%' => true,
        c => !should_escape(c, mode),
    })
}

impl Url {
    /// Go `URL.EscapedPath`.
    pub fn escaped_path(&self) -> String {
        if !self.raw_path.is_empty() && valid_encoded(&self.raw_path, Mode::Path) {
            if let Ok(p) = unescape(&self.raw_path, Mode::Path) {
                if p == self.path {
                    return self.raw_path.clone();
                }
            }
        }
        if self.path == "*" {
            return "*".into();
        }
        escape(&self.path, Mode::Path)
    }

    /// Go `URL.Hostname`.
    pub fn hostname(&self) -> String {
        split_host_port(&self.host).0
    }

    /// Go `URL.Port`.
    pub fn port(&self) -> String {
        split_host_port(&self.host).1
    }

    /// Go `URL.Query`: the first value of each key (`Values.Get`) is what callers use, so the
    /// full multimap is returned.
    pub fn query(&self) -> Values {
        parse_query(&self.raw_query).0
    }
}

/// Go `url.Values`.
#[derive(Clone, Debug, Default)]
pub struct Values(pub HashMap<String, Vec<String>>);

impl Values {
    /// Go `Values.Get`.
    pub fn get(&self, key: &str) -> String {
        self.0.get(key).and_then(|v| v.first()).cloned().unwrap_or_default()
    }
}

/// Go `url.ParseQuery`: the values parsed so far and the first error.
pub fn parse_query(query: &str) -> (Values, Option<Error>) {
    let mut m = Values::default();
    let mut err: Option<Error> = None;
    let mut query = query;
    while !query.is_empty() {
        let key;
        match query.split_once('&') {
            Some((k, r)) => {
                key = k;
                query = r;
            }
            None => {
                key = query;
                query = "";
            }
        }
        if key.contains(';') {
            err = Some(Error("invalid semicolon separator in query".into()));
            continue;
        }
        if key.is_empty() {
            continue;
        }
        let (key, value) = key.split_once('=').unwrap_or((key, ""));
        let key = match query_unescape(key) {
            Ok(k) => k,
            Err(e) => {
                err.get_or_insert(e);
                continue;
            }
        };
        let value = match query_unescape(value) {
            Ok(v) => v,
            Err(e) => {
                err.get_or_insert(e);
                continue;
            }
        };
        m.0.entry(key).or_default().push(value);
    }
    (m, err)
}

impl fmt::Display for Url {
    /// Go `URL.String` (the path is written in its escaped form).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut buf = String::new();
        if !self.scheme.is_empty() {
            buf.push_str(&self.scheme);
            buf.push(':');
        }
        if !self.opaque.is_empty() {
            buf.push_str(&self.opaque);
        } else {
            if !self.scheme.is_empty() || !self.host.is_empty() || self.user.is_some() {
                if self.omit_host && self.host.is_empty() && self.user.is_none() {
                    // omit empty host
                } else {
                    if !self.host.is_empty() || !self.path.is_empty() || self.user.is_some() {
                        buf.push_str("//");
                    }
                    if let Some(ui) = &self.user {
                        buf.push_str(&ui.to_string());
                        buf.push('@');
                    }
                    if !self.host.is_empty() {
                        buf.push_str(&escape(&self.host, Mode::Host));
                    }
                }
            }
            let path = self.escaped_path();
            if !path.is_empty() && !path.starts_with('/') && !self.host.is_empty() {
                buf.push('/');
            }
            if buf.is_empty() {
                // a first path segment containing a colon must be prefixed with "./"
                let seg = path.split('/').next().unwrap_or("");
                if seg.contains(':') {
                    buf.push_str("./");
                }
            }
            buf.push_str(&path);
        }
        if self.force_query || !self.raw_query.is_empty() {
            buf.push('?');
            buf.push_str(&self.raw_query);
        }
        if !self.fragment.is_empty() {
            buf.push('#');
            buf.push_str(&escape(&self.fragment, Mode::Fragment));
        }
        f.write_str(&buf)
    }
}
