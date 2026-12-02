//! The subset of Go's `net/url` the multi-tenancy checks use: `url.Parse`, `URL.Query` and
//! `url.Values.Encode`, with Go's validation rules.

use std::collections::BTreeMap;

/// A parsed URL (the fields the authorization code reads).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Url {
    pub scheme: String,
    pub opaque: String,
    pub host: String,
    pub path: String,
    pub raw_query: String,
    pub fragment: String,
}

impl std::fmt::Display for Url {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.scheme.is_empty() {
            write!(f, "{}:", self.scheme)?;
        }
        if !self.opaque.is_empty() {
            f.write_str(&self.opaque)?;
        } else {
            if !self.scheme.is_empty() || !self.host.is_empty() {
                if !self.host.is_empty() || !self.path.is_empty() {
                    f.write_str("//")?;
                }
                f.write_str(&self.host)?;
            }
            f.write_str(&self.path)?;
        }
        if !self.raw_query.is_empty() {
            write!(f, "?{}", self.raw_query)?;
        }
        if !self.fragment.is_empty() {
            write!(f, "#{}", self.fragment)?;
        }
        Ok(())
    }
}

/// `url.Values`: key to its values in order of appearance.
pub type Values = BTreeMap<String, Vec<String>>;

fn url_error(op: &str, url: &str, e: &str) -> String {
    format!("{} {:?}: {}", op, url, e)
}

/// Go `url.Parse`.
pub fn parse(raw: &str) -> Result<Url, String> {
    // Cut off #frag
    let (u, frag) = match raw.split_once('#') {
        Some((a, b)) => (a, b),
        None => (raw, ""),
    };
    let mut url = parse_inner(u, false).map_err(|e| url_error("parse", u, &e))?;
    if frag.is_empty() {
        return Ok(url);
    }
    url.fragment = unescape(frag, false).map_err(|e| url_error("parse", raw, &e))?;
    Ok(url)
}

fn get_scheme(raw: &str) -> Result<(String, String), String> {
    for (i, c) in raw.char_indices() {
        match c {
            'a'..='z' | 'A'..='Z' => {}
            '0'..='9' | '+' | '-' | '.' => {
                if i == 0 {
                    return Ok((String::new(), raw.to_string()));
                }
            }
            ':' => {
                if i == 0 {
                    return Err("missing protocol scheme".into());
                }
                return Ok((raw[..i].to_string(), raw[i + 1..].to_string()));
            }
            // we have encountered an invalid character, so there is no valid scheme
            _ => return Ok((String::new(), raw.to_string())),
        }
    }
    Ok((String::new(), raw.to_string()))
}

fn parse_inner(raw: &str, via_request: bool) -> Result<Url, String> {
    if raw.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
        return Err("net/url: invalid control character in URL".into());
    }
    if raw.is_empty() && via_request {
        return Err("empty url".into());
    }
    let mut url = Url::default();
    if raw == "*" {
        url.path = "*".into();
        return Ok(url);
    }
    let (scheme, mut rest) = get_scheme(raw)?;
    url.scheme = scheme.to_lowercase();
    if let Some(stripped) = rest.strip_suffix('?') {
        if stripped.matches('?').count() == 0 {
            rest = stripped.to_string(); // ForceQuery
        }
    } else if let Some((r, q)) = rest.split_once('?') {
        url.raw_query = q.to_string();
        rest = r.to_string();
    }
    if !rest.starts_with('/') {
        if !url.scheme.is_empty() {
            // We consider rootless paths per RFC 3986 as opaque.
            url.opaque = rest;
            return Ok(url);
        }
        if via_request {
            return Err("invalid URI for request".into());
        }
        // Avoid confusion with malformed schemes, like cache_object:foo/bar.
        if let Some(colon) = rest.find(':') {
            if rest.find('/').map_or(true, |s| colon < s) {
                return Err("first path segment in URL cannot contain colon".into());
            }
        }
    }
    if (!url.scheme.is_empty() || !via_request && !rest.starts_with("///")) && rest.starts_with("//") {
        let after = &rest[2..];
        let (authority, r) = match after.find('/') {
            Some(i) => (&after[..i], &after[i..]),
            None => (after, ""),
        };
        url.host = parse_authority(authority)?;
        rest = r.to_string();
    }
    url.path = unescape(&rest, false)?;
    Ok(url)
}

fn parse_authority(authority: &str) -> Result<String, String> {
    let host = match authority.rfind('@') {
        None => authority,
        Some(i) => {
            let userinfo = &authority[..i];
            if !valid_userinfo(userinfo) {
                return Err("net/url: invalid userinfo".into());
            }
            &authority[i + 1..]
        }
    };
    parse_host(host)
}

fn valid_userinfo(s: &str) -> bool {
    s.chars().all(|c| c.is_ascii_alphanumeric() || "-._:~!$&'()*+,;=%@".contains(c))
}

fn parse_host(host: &str) -> Result<String, String> {
    if host.starts_with('[') {
        // IPv6 literal (optionally with zone)
        let i = host.rfind(']').ok_or_else(|| "missing ']' in host".to_string())?;
        let colon_port = &host[i + 1..];
        if !valid_optional_port(colon_port) {
            return Err(format!("invalid port {:?} after host", colon_port));
        }
        return Ok(host.to_string());
    } else if let Some(i) = host.rfind(':') {
        let colon_port = &host[i..];
        if !valid_optional_port(colon_port) {
            return Err(format!("invalid port {:?} after host", colon_port));
        }
    }
    unescape(host, true)
}

fn valid_optional_port(port: &str) -> bool {
    if port.is_empty() {
        return true;
    }
    match port.strip_prefix(':') {
        Some(p) => p.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

fn ishex(c: u8) -> bool {
    c.is_ascii_hexdigit()
}

fn unhex(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => c - b'A' + 10,
    }
}

/// Go `unescape` for the path/host (`host`) and query-component (`!host`, `+` is a space for
/// query) modes. Only the host and path modes of `url.Parse` and `QueryUnescape` are needed.
fn unescape_mode(s: &str, mode: Mode) -> Result<String, String> {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                if i + 2 >= b.len() || !ishex(b[i + 1]) || !ishex(b[i + 2]) {
                    let rest = &b[i..];
                    let rest = if rest.len() > 3 { &rest[..3] } else { rest };
                    return Err(format!("invalid URL escape {:?}", String::from_utf8_lossy(rest)));
                }
                if mode == Mode::Host && unhex(b[i + 1]) < 8 && &s[i..i + 3] != "%25" {
                    return Err(format!("invalid URL escape {:?}", &s[i..i + 3]));
                }
                out.push(unhex(b[i + 1]) << 4 | unhex(b[i + 2]));
                i += 3;
            }
            b'+' if mode == Mode::Query => {
                out.push(b' ');
                i += 1;
            }
            c => {
                if mode == Mode::Host && c < 0x80 && should_escape_host(c) {
                    return Err(format!("invalid character {:?} in host name", c as char));
                }
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Host,
    Path,
    Query,
}

fn unescape(s: &str, host: bool) -> Result<String, String> {
    unescape_mode(s, if host { Mode::Host } else { Mode::Path })
}

/// Go `shouldEscape(c, encodeHost)` for ASCII bytes: true when the character is not allowed
/// unescaped in a host.
fn should_escape_host(c: u8) -> bool {
    if c.is_ascii_alphanumeric() {
        return false;
    }
    match c {
        b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'=' | b':' | b'[' | b']' | b'<' | b'>' | b'"' | b'-' | b'_' | b'.' | b'~' => false,
        _ => true,
    }
}

/// Go `URL.Query`: errors are ignored (malformed pairs are dropped).
pub fn query(raw_query: &str) -> Values {
    let mut m: Values = BTreeMap::new();
    let mut q = raw_query;
    while !q.is_empty() {
        let (key, rest) = match q.split_once('&') {
            Some((k, r)) => (k, r),
            None => (q, ""),
        };
        q = rest;
        if key.contains(';') {
            continue; // invalid semicolon separator in query
        }
        if key.is_empty() {
            continue;
        }
        let (k, v) = match key.split_once('=') {
            Some((k, v)) => (k, v),
            None => (key, ""),
        };
        let (k, v) = match (unescape_mode(k, Mode::Query), unescape_mode(v, Mode::Query)) {
            (Ok(k), Ok(v)) => (k, v),
            _ => continue,
        };
        m.entry(k).or_default().push(v);
    }
    m
}

/// Go `url.QueryEscape`.
pub fn query_escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Go `Values.Encode`: keys sorted.
pub fn encode(v: &Values) -> String {
    let mut parts = Vec::new();
    for (k, vs) in v {
        for val in vs {
            parts.push(format!("{}={}", query_escape(k), query_escape(val)));
        }
    }
    parts.join("&")
}
