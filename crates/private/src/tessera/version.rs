//! Port of `tessera_version_checker.go` and `tessera_version_reader.go`.

use crate::engine::{self, Feature};
use crate::http::Client;

pub const VERSION_LENGTH: usize = 3;

pub type Version = [u64; VERSION_LENGTH];

pub const ZERO: Version = [0, 0, 0];
pub const PRIVACY_ENHANCEMENTS_VERSION: Version = [2, 0, 0];
pub const MULTITENANCY_VERSION: Version = [2, 1, 0];
pub const MULTIPLE_PRIVATE_STATES_VERSION: Version = [3, 0, 0];
pub const MANDATORY_RECIPIENTS_VERSION: Version = [4, 0, 0];

/// Go `tesseraVersionFeatures`.
pub fn tessera_version_features(version: Version) -> Vec<Feature> {
    let feature_versions = [
        (engine::PRIVACY_ENHANCEMENTS, PRIVACY_ENHANCEMENTS_VERSION),
        (engine::MULTI_TENANCY, MULTITENANCY_VERSION),
        (engine::MULTIPLE_PRIVATE_STATES, MULTIPLE_PRIVATE_STATES_VERSION),
        (engine::MANDATORY_RECIPIENTS, MANDATORY_RECIPIENTS_VERSION),
    ];
    feature_versions.iter().filter(|(_, v)| compare_versions(version, *v) >= 0).map(|(f, _)| *f).collect()
}

/// Go `compareVersions`: 1 if v1 > v2, -1 if v1 < v2, 0 if equal.
pub fn compare_versions(v1: Version, v2: Version) -> i32 {
    for i in 0..VERSION_LENGTH {
        if v1[i] > v2[i] {
            return 1;
        } else if v1[i] < v2[i] {
            return -1;
        }
    }
    0
}

/// The leftmost match of `([0-9]+)\.([0-9]+)(\.([0-9]+))?` style patterns: returns the captured
/// digit runs. `parts` is 3 for the major.mid.minor expression and 2 for major.mid.
fn find_version(s: &[u8], parts: usize) -> Option<Vec<&[u8]>> {
    let digits = |from: usize| -> usize {
        let mut i = from;
        while i < s.len() && s[i].is_ascii_digit() {
            i += 1;
        }
        i
    };
    'outer: for start in 0..s.len() {
        if !s[start].is_ascii_digit() {
            continue;
        }
        // a match must start at the beginning of a digit run to be leftmost-longest; also
        // allow starting inside a run (regexp tries every start position)
        let mut caps = Vec::new();
        let mut pos = start;
        for p in 0..parts {
            let end = digits(pos);
            if end == pos {
                continue 'outer;
            }
            caps.push(&s[pos..end]);
            pos = end;
            if p + 1 < parts {
                if pos < s.len() && s[pos] == b'.' {
                    pos += 1;
                } else {
                    continue 'outer;
                }
            }
        }
        return Some(caps);
    }
    None
}

/// Go `parseVersion`.
pub fn parse_version(version: &[u8]) -> Result<Version, String> {
    let submatch = if let Some(m) = find_version(version, 3) {
        m
    } else if let Some(m) = find_version(version, 2) {
        m
    } else {
        return Err("input does not match the expected version pattern".into());
    };
    let mut res = ZERO;
    for (idx, val) in submatch.iter().enumerate() {
        let s = std::str::from_utf8(val).unwrap();
        res[idx] = s.parse::<u64>().map_err(|_| format!("strconv.ParseUint: parsing {:?}: value out of range", s))?;
    }
    Ok(res)
}

pub const API_VERSION_1: &str = "1.0";

/// Go `RetrieveTesseraAPIVersion`.
pub fn retrieve_tessera_api_version(client: &Client) -> String {
    let res = match client.get("/version/api") {
        Ok(r) => r,
        Err(e) => {
            log::error!("Error invoking the tessera /version/api API: err={}", e);
            return API_VERSION_1.into();
        }
    };
    if res.status != 200 {
        log::error!("Invalid status code returned by the tessera /version/api API: {}.", res.status);
        return API_VERSION_1.into();
    }
    let versions: Vec<String> = match crate::json::decode_first(&res.body) {
        Ok(serde_json::Value::Array(a)) if a.iter().all(|v| v.is_string() || v.is_null()) => a.iter().map(|v| v.as_str().unwrap_or("").to_string()).collect(),
        Ok(serde_json::Value::Null) => vec![],
        Ok(_) | Err(_) => {
            log::error!("Unable to deserialize the tessera response for /version/api API:");
            return API_VERSION_1.into();
        }
    };
    if versions.is_empty() {
        log::error!("Expecting at least one API version to be returned by the tessera /version/api API.");
        return API_VERSION_1.into();
    }
    // pick the latest version from the versions array
    let mut latest_version = API_VERSION_1.to_string();
    let mut latest_parsed = parse_version(latest_version.as_bytes()).unwrap_or(ZERO);
    for ver in &versions {
        if ver.is_empty() {
            log::error!("Invalid (empty) version returned by the tessera /version/api API. Skipping value.");
            continue;
        }
        let parsed = match parse_version(ver.as_bytes()) {
            Ok(p) => p,
            Err(_) => {
                log::error!("Unable to parse version returned by the tessera /version/api API: {}. Skipping value.", ver);
                continue;
            }
        };
        if compare_versions(parsed, latest_parsed) > 0 {
            latest_version = ver.clone();
            latest_parsed = parsed;
        }
    }
    log::info!("Tessera API version: {}", latest_version);
    latest_version
}
