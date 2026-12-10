//! Port of `accounts/url.go`.

use crate::Error;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Go `URL`: a scheme identifying the account backend and a path identifying the entity.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Url {
    pub scheme: String,
    pub path: String,
}

/// Go `parseURL`.
pub fn parse_url(url: &str) -> Result<Url, Error> {
    let parts: Vec<&str> = url.split("://").collect();
    if parts.len() != 2 || parts[0].is_empty() {
        return Err(Error::other("protocol scheme missing"));
    }
    Ok(Url { scheme: parts[0].to_string(), path: parts[1].to_string() })
}

impl Url {
    pub fn new(scheme: &str, path: &str) -> Url {
        Url { scheme: scheme.into(), path: path.into() }
    }

    /// Go `TerminalString`: the URL, cut to 32 bytes with a trailing `..`.
    pub fn terminal_string(&self) -> String {
        let url = self.to_string();
        if url.len() > 32 {
            // Go slices bytes: url[:31] + ".."
            let mut s = String::from_utf8_lossy(&url.as_bytes()[..31]).into_owned();
            s.push_str("..");
            return s;
        }
        url
    }

    /// Go `Cmp`: -1, 0 or 1.
    pub fn cmp_url(&self, other: &Url) -> i32 {
        let o = if self.scheme == other.scheme { self.path.cmp(&other.path) } else { self.scheme.cmp(&other.scheme) };
        o as i32
    }
}

impl std::fmt::Display for Url {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.scheme.is_empty() {
            write!(f, "{}://{}", self.scheme, self.path)
        } else {
            f.write_str(&self.path)
        }
    }
}

impl Serialize for Url {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Url {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Url, D::Error> {
        let s = String::deserialize(d)?;
        parse_url(&s).map_err(|e| serde::de::Error::custom(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_parsing() {
        let url = parse_url("https://ethereum.org").unwrap();
        assert_eq!(url.scheme, "https");
        assert_eq!(url.path, "ethereum.org");
        assert!(parse_url("ethereum.org").is_err());
    }

    #[test]
    fn url_string() {
        assert_eq!(Url::new("https", "ethereum.org").to_string(), "https://ethereum.org");
        assert_eq!(Url::new("", "ethereum.org").to_string(), "ethereum.org");
    }

    #[test]
    fn url_json() {
        let url = Url::new("https", "ethereum.org");
        assert_eq!(serde_json::to_string(&url).unwrap(), "\"https://ethereum.org\"");
        let u: Url = serde_json::from_str("\"https://ethereum.org\"").unwrap();
        assert_eq!(u, url);
    }

    #[test]
    fn url_comparison() {
        let u = Url::new;
        let tests = [
            (u("https", "ethereum.org"), u("https", "ethereum.org"), 0),
            (u("http", "ethereum.org"), u("https", "ethereum.org"), -1),
            (u("https", "ethereum.org/a"), u("https", "ethereum.org"), 1),
            (u("https", "abc.org"), u("https", "ethereum.org"), -1),
        ];
        for (i, (a, b, want)) in tests.iter().enumerate() {
            assert_eq!(a.cmp_url(b), *want, "test {i}");
        }
    }
}
