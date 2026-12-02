//! Port of Quorum's `rpc/security.go` and `rpc/context.go`, together with the small parts of
//! `plugin/security` (authentication manager contract and the plugin token types) and
//! `multitenancy` (`ExtractPSI`, `IsPSIAuthorized`) that the RPC layer calls.
//!
//! The plugin SDK protobuf types are re-implemented as plain structs; the plugin and
//! multitenancy crates adapt their own types to [`AuthenticationManager`].

use crate::context::Context;
use crate::error::Error;
use async_trait::async_trait;
use hyper::http::HeaderMap;
use quorum_types::PrivateStateIdentifier;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const HTTP_AUTHORIZATION_HEADER: &str = "Authorization";
pub const HTTP_PRIVATE_STATE_IDENTIFIER_HEADER: &str = "Quorum-PSI";
pub const QUERY_PRIVATE_STATE_IDENTIFIER_PARAM_NAME: &str = "PSI";
pub const ENV_VAR_PRIVATE_STATE_IDENTIFIER: &str = "QUORUM_PSI";
/// Go `multitenancy.SchemePSI`.
pub const SCHEME_PSI: &str = "psi";

/// Go `HttpCredentialsProviderFunc`: returns the token injected in the `Authorization`
/// request header.
pub type HttpCredentialsProviderFunc = Arc<dyn Fn(&Context) -> Result<String, Error> + Send + Sync>;

/// Go `PSIProviderFunc`: returns the value injected in the `Quorum-PSI` header for HTTP/WS
/// transports and encoded into the JSON message ID for IPC/in-process transports.
pub type PsiProviderFunc = Arc<dyn Fn(&Context) -> Result<PrivateStateIdentifier, Error> + Send + Sync>;

/// Protobuf `Timestamp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Timestamp {
    pub seconds: i64,
    pub nanos: i32,
}

impl Timestamp {
    /// `timestamppb.New(t)`.
    pub fn from_system_time(t: SystemTime) -> Timestamp {
        match t.duration_since(UNIX_EPOCH) {
            Ok(d) => Timestamp { seconds: d.as_secs() as i64, nanos: d.subsec_nanos() as i32 },
            Err(e) => {
                let d = e.duration();
                let (mut s, mut n) = (-(d.as_secs() as i64), -(d.subsec_nanos() as i32));
                if n < 0 {
                    s -= 1;
                    n += 1_000_000_000;
                }
                Timestamp { seconds: s, nanos: n }
            }
        }
    }

    /// `ts.CheckValid()`; the error texts are those of `timestamppb`.
    pub fn check_valid(ts: Option<&Timestamp>) -> Result<(), String> {
        const MIN: i64 = -62135596800;
        const MAX: i64 = 253402300799;
        match ts {
            None => Err("proto: invalid nil Timestamp".to_string()),
            Some(t) if t.seconds < MIN => Err(format!("proto: timestamp ({}) before 0001-01-01", t.fmt_proto())),
            Some(t) if t.seconds > MAX => Err(format!("proto: timestamp ({}) after 9999-12-31", t.fmt_proto())),
            Some(t) if t.nanos < 0 || t.nanos >= 1_000_000_000 => {
                Err(format!("proto: timestamp ({}) has out-of-range nanos", t.fmt_proto()))
            }
            Some(_) => Ok(()),
        }
    }

    fn fmt_proto(&self) -> String {
        let mut s = String::new();
        if self.seconds != 0 {
            s.push_str(&format!("seconds:{}", self.seconds));
        }
        if self.nanos != 0 {
            if !s.is_empty() {
                s.push(' ');
            }
            s.push_str(&format!("nanos:{}", self.nanos));
        }
        s
    }

    /// `ts.AsTime()` as a `SystemTime`.
    pub fn as_system_time(&self) -> SystemTime {
        if self.seconds >= 0 {
            UNIX_EPOCH + std::time::Duration::new(self.seconds as u64, self.nanos as u32)
        } else {
            UNIX_EPOCH - std::time::Duration::from_secs((-self.seconds) as u64) + std::time::Duration::from_nanos(self.nanos as u64)
        }
    }
}

/// Plugin SDK `GrantedAuthority`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GrantedAuthority {
    /// `geth` RPC API namespace, e.g. rpc, eth, admin, debug.
    pub service: String,
    /// `geth` RPC API function, e.g. nodeInfo, blockNumber.
    pub method: String,
    /// Raw string of the granted authority value.
    pub raw: String,
}

/// Plugin SDK `PreAuthenticatedAuthenticationToken`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PreAuthenticatedToken {
    pub raw_token: Vec<u8>,
    pub expired_at: Option<Timestamp>,
    pub authorities: Vec<GrantedAuthority>,
}

/// Go `security.AuthenticationManager`.
#[async_trait]
pub trait AuthenticationManager: Send + Sync {
    async fn authenticate(&self, token: &str) -> Result<PreAuthenticatedToken, Error>;
    async fn is_enabled(&self) -> Result<bool, Error>;
}

/// Go `security.DisabledAuthenticationManager`.
#[derive(Debug, Default, Clone, Copy)]
pub struct DisabledAuthenticationManager;

#[async_trait]
impl AuthenticationManager for DisabledAuthenticationManager {
    async fn authenticate(&self, _token: &str) -> Result<PreAuthenticatedToken, Error> {
        Err(Error::Other("not supported operation".to_string()))
    }

    async fn is_enabled(&self) -> Result<bool, Error> {
        Ok(false)
    }
}

/// The security-related values Go keeps in a `context.Context` (`SecurityContext`): what a
/// codec learned while authenticating the transport.
#[derive(Clone, Default)]
pub struct SecurityContext {
    /// Set by the server to indicate if it supports multitenancy.
    pub is_multitenant: bool,
    /// Error saved during authentication before processing the request body.
    pub authentication_error: Option<Error>,
    /// The pre-authenticated token once authenticated.
    pub preauthenticated_token: Option<Arc<PreAuthenticatedToken>>,
    /// The private state the request asks for.
    pub request_psi: Option<PrivateStateIdentifier>,
    /// The authorized private state being operated on for the request.
    pub psi: Option<PrivateStateIdentifier>,
    pub credentials_provider: Option<HttpCredentialsProviderFunc>,
    pub psi_provider: Option<PsiProviderFunc>,
}

impl std::fmt::Debug for SecurityContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecurityContext")
            .field("is_multitenant", &self.is_multitenant)
            .field("authentication_error", &self.authentication_error)
            .field("preauthenticated_token", &self.preauthenticated_token)
            .field("request_psi", &self.request_psi)
            .field("psi", &self.psi)
            .finish()
    }
}

/// Go `extractToken`.
pub fn extract_token(headers: &HeaderMap) -> Option<String> {
    let token = headers.get(HTTP_AUTHORIZATION_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("");
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

/// Go `verifyExpiration`.
pub fn verify_expiration(token: Option<&PreAuthenticatedToken>) -> Result<(), Error> {
    let token = match token {
        Some(t) => t,
        None => return Ok(()),
    };
    if let Err(e) = Timestamp::check_valid(token.expired_at.as_ref()) {
        return Err(Error::Other(format!("invalid timestamp in token: {}", e)));
    }
    let expired_at = token.expired_at.as_ref().map(|t| t.as_system_time()).unwrap_or(UNIX_EPOCH);
    if SystemTime::now() < expired_at {
        return Ok(());
    }
    Err(Error::security("token expired"))
}

/// Go `verifyAccess`.
pub fn verify_access(service: &str, method: &str, authorities: &[GrantedAuthority]) -> Result<(), Error> {
    for a in authorities {
        if (a.service == "*" && a.method == "*")
            || (a.service == "*" && a.method == method)
            || (a.service == service && a.method == "*")
            || (a.service == service && a.method == method)
        {
            return Ok(());
        }
    }
    Err(Error::security(format!("{}_{} - access denied", service, method)))
}

/// A minimal `url.Parse` for granted-authority strings: the lower-cased scheme and the host
/// (including any port); `None` when Go's `url.Parse` would fail.
fn parse_authority_url(raw: &str) -> Option<(String, String)> {
    if raw.bytes().any(|c| c < 0x20 || c == 0x7f) {
        return None;
    }
    let mut scheme = String::new();
    let mut rest = raw;
    if let Some(colon) = raw.find(':') {
        let cand = &raw[..colon];
        let valid = !cand.is_empty()
            && cand.chars().next().map_or(false, |c| c.is_ascii_alphabetic())
            && cand.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.');
        if valid {
            scheme = cand.to_ascii_lowercase();
            rest = &raw[colon + 1..];
        } else if !raw[..colon].contains('/') {
            // Go: "first path segment in URL cannot contain colon"
            return None;
        }
    }
    let mut host = String::new();
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(|c| c == '/' || c == '?' || c == '#').unwrap_or(after.len());
        let authority = &after[..end];
        host = match authority.rfind('@') {
            Some(i) => authority[i + 1..].to_string(),
            None => authority.to_string(),
        };
    }
    Some((scheme, host))
}

/// Go `multitenancy.IsPSIAuthorized`: only the PSI is matched.
pub fn is_psi_authorized(token: &PreAuthenticatedToken, psi: &PrivateStateIdentifier) -> Result<bool, Error> {
    for granted in &token.authorities {
        let (scheme, host) = match parse_authority_url(&granted.raw) {
            Some(v) => v,
            None => continue,
        };
        if SCHEME_PSI.eq_ignore_ascii_case(&scheme) && psi.0.to_lowercase() == host.to_lowercase() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Go `multitenancy.ExtractPSI`: a single PSI found in the granted scope.
pub fn extract_psi_from_token(token: &PreAuthenticatedToken) -> Result<PrivateStateIdentifier, Error> {
    let mut found = false;
    let mut authorized = String::new();
    for granted in &token.authorities {
        let (scheme, host) = match parse_authority_url(&granted.raw) {
            Some(v) => v,
            None => continue,
        };
        if scheme != SCHEME_PSI {
            continue;
        }
        // already captured
        if host == authorized {
            continue;
        }
        if found {
            return Err(Error::Other("found multiple authorized private state identifiers".to_string()));
        }
        found = true;
        authorized = host;
    }
    if !found {
        return Err(Error::Other("no private state identifiers found".to_string()));
    }
    Ok(PrivateStateIdentifier(authorized))
}

/// Go `SecureCall`: checks if a call is authorized using the security context and returns
/// the verified security context. Token expiration is checked for every call.
pub fn secure_call(sec_ctx: Option<&SecurityContext>, method: &str) -> Result<SecurityContext, Error> {
    let sec_ctx = match sec_ctx {
        Some(c) => c,
        None => return Ok(SecurityContext::default()),
    };
    if let Some(e) = &sec_ctx.authentication_error {
        return Err(e.clone());
    }
    let mut out = sec_ctx.clone();
    if let Some(token) = &sec_ctx.preauthenticated_token {
        verify_expiration(Some(token))?;
        let mut elem = method.splitn(2, '_');
        let (service, name) = (elem.next().unwrap_or(""), elem.next());
        match name {
            None => log::warn!("unsupported method when performing authorization check method={}", method),
            Some(name) => verify_access(service, name, &token.authorities)?,
        }
        // authorization check for PSI when multitenancy is enabled
        if sec_ctx.is_multitenant {
            let authorized = match &sec_ctx.request_psi {
                // let's try to extract from token
                None => extract_psi_from_token(token)?,
                Some(request_psi) => {
                    if !is_psi_authorized(token, request_psi)? {
                        return Err(Error::Other("not authorized".to_string()));
                    }
                    request_psi.clone()
                }
            };
            log::debug!("Determined authorized PSI psi={}", authorized);
            out.psi = Some(authorized);
        }
    }
    Ok(out)
}

/// Parses a URL query like Go `url.ParseQuery`; pairs that fail to parse (a `;` separator or
/// a bad escape) are dropped.
pub fn parse_query(raw: &str) -> Vec<(String, String)> {
    fn unescape(s: &str) -> Option<String> {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'%' => {
                    let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
                    out.push(u8::from_str_radix(h, 16).ok()?);
                    i += 3;
                }
                b'+' => {
                    out.push(b' ');
                    i += 1;
                }
                c => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        Some(String::from_utf8_lossy(&out).into_owned())
    }
    let mut out = Vec::new();
    for pair in raw.split('&') {
        if pair.is_empty() || pair.contains(';') {
            continue;
        }
        let (k, v) = match pair.find('=') {
            Some(i) => (&pair[..i], &pair[i + 1..]),
            None => (pair, ""),
        };
        if let (Some(k), Some(v)) = (unescape(k), unescape(v)) {
            out.push((k, v));
        }
    }
    out
}

/// `url.Values.Get(key)`.
pub fn query_get(query: Option<&str>, key: &str) -> Option<String> {
    parse_query(query.unwrap_or("")).into_iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// Go `extractPSI`: from the HTTP header, then the URL query; the second value tells if the
/// user provided one (otherwise the default PSI is returned).
pub fn extract_psi(headers: &HeaderMap, query: Option<&str>) -> (PrivateStateIdentifier, bool) {
    let mut psi = headers.get(HTTP_PRIVATE_STATE_IDENTIFIER_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if psi.is_empty() {
        psi = query_get(query, QUERY_PRIVATE_STATE_IDENTIFIER_PARAM_NAME).unwrap_or_default();
    }
    if psi.is_empty() {
        return (PrivateStateIdentifier::default_psi(), false);
    }
    (PrivateStateIdentifier(psi), true)
}

/// Go `AuthenticateHttpRequest`: authenticates an HTTP request with `manager` and returns
/// `ctx` extended with the request PSI, the token or the authentication error.
pub async fn authenticate_http_request(
    mut ctx: SecurityContext,
    headers: &HeaderMap,
    query: Option<&str>,
    manager: &dyn AuthenticationManager,
) -> SecurityContext {
    let (user_provided_psi, found) = extract_psi(headers, query);
    if found {
        ctx.request_psi = Some(user_provided_psi.clone());
    }
    match manager.is_enabled().await {
        Err(e) => {
            // this indicates a failure in the plugin. We don't want any subsequent request unchecked
            log::error!("failure when checking if authentication manager is enabled err={}", e);
            ctx.authentication_error = Some(Error::security("internal error"));
            return ctx;
        }
        Ok(false) => {
            // node is not configured to be multitenant but MPS is enabled
            ctx.psi = Some(user_provided_psi);
            return ctx;
        }
        Ok(true) => {}
    }
    match extract_token(headers) {
        Some(token) => match manager.authenticate(&token).await {
            Ok(t) => ctx.preauthenticated_token = Some(Arc::new(t)),
            Err(e) => ctx.authentication_error = Some(Error::security(e.to_string())),
        },
        None => ctx.authentication_error = Some(Error::security("missing access token")),
    }
    ctx
}

/// Go `resolvePSIProvider`: enriches `ctx` with a PSI provider if a PSI is found in the
/// endpoint's query (http, https, ws, wss) or the `QUORUM_PSI` environment variable (which
/// takes precedence).
pub fn resolve_psi_provider(ctx: &Context, endpoint: &str) -> Context {
    let mut raw_psi = String::new();
    // first take from endpoint
    if let Some((scheme, rest)) = endpoint.split_once("://") {
        if matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https" | "ws" | "wss") {
            let query = rest.split('#').next().unwrap_or("").split_once('?').map(|(_, q)| q);
            raw_psi = query_get(query, QUERY_PRIVATE_STATE_IDENTIFIER_PARAM_NAME).unwrap_or_default();
        }
    }
    // then from the env variable
    if let Ok(value) = std::env::var(ENV_VAR_PRIVATE_STATE_IDENTIFIER) {
        if !value.is_empty() {
            raw_psi = value;
        }
    }
    if raw_psi.is_empty() {
        return ctx.clone();
    }
    let f: PsiProviderFunc = Arc::new(move |_| Ok(PrivateStateIdentifier(raw_psi.clone())));
    ctx.with_psi_provider(f)
}

/// Go `encodePSI`: includes the counter and the PSI in a JSON message ID, i.e. `32` becomes
/// `"<psi>/32"`.
pub fn encode_psi(id_counter: &[u8], psi: &PrivateStateIdentifier) -> Vec<u8> {
    if psi.0.is_empty() {
        return id_counter.to_vec();
    }
    let mut out = Vec::with_capacity(id_counter.len() + psi.0.len() + 3);
    out.push(b'"');
    out.extend_from_slice(psi.0.as_bytes());
    out.push(b'/');
    out.extend_from_slice(id_counter);
    out.push(b'"');
    out
}

/// Go `decodePSI`: extracts the PSI from an encoded JSON message ID; the default PSI if not
/// found.
pub fn decode_psi(id: Option<&[u8]>) -> PrivateStateIdentifier {
    let id = match id {
        Some(i) => i,
        None => return PrivateStateIdentifier::default_psi(),
    };
    if id.first() != Some(&b'"') || id.last() != Some(&b'"') {
        return PrivateStateIdentifier::default_psi();
    }
    match id.iter().position(|&c| c == b'/') {
        None => PrivateStateIdentifier::default_psi(),
        Some(sep) => PrivateStateIdentifier(String::from_utf8_lossy(&id[1..sep]).into_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn token(expires_in: i64, auths: &[(&str, &str)]) -> PreAuthenticatedToken {
        let now = Timestamp::from_system_time(SystemTime::now());
        PreAuthenticatedToken {
            raw_token: vec![],
            expired_at: Some(Timestamp { seconds: now.seconds + expires_in, nanos: now.nanos }),
            authorities: auths
                .iter()
                .map(|(s, m)| GrantedAuthority { service: s.to_string(), method: m.to_string(), raw: String::new() })
                .collect(),
        }
    }

    fn ga(service: &str, method: &str) -> GrantedAuthority {
        GrantedAuthority { service: service.into(), method: method.into(), raw: String::new() }
    }

    #[test]
    fn verify_access_cases() {
        assert!(verify_access("xyz", "abc", &[ga("bar", "foo")]).is_err());
        assert!(verify_access("xyz", "abc", &[]).is_err());
        assert!(verify_access("bar", "foo", &[ga("xyz", "abc"), ga("bar", "foo")]).is_ok());
        assert!(verify_access("bar", "foo", &[ga("xyz", "abc"), ga("*", "foo")]).is_ok());
        assert!(verify_access("bar", "foo", &[ga("xyz", "abc"), ga("bar", "*")]).is_ok());
        assert!(verify_access("bar", "foo", &[ga("*", "*")]).is_ok());
        assert_eq!(verify_access("a", "b", &[]).unwrap_err().to_string(), "a_b - access denied");
        assert_eq!(verify_access("a", "b", &[]).unwrap_err().error_code(), Some(-32001));
    }

    #[test]
    fn verify_expiration_cases() {
        assert!(verify_expiration(Some(&token(60, &[]))).is_ok());
        assert!(verify_expiration(Some(&token(-60, &[]))).is_err());
        assert!(verify_expiration(None).is_ok());
        let nil = PreAuthenticatedToken::default();
        assert_eq!(
            verify_expiration(Some(&nil)).unwrap_err().to_string(),
            "invalid timestamp in token: proto: invalid nil Timestamp"
        );
    }

    #[test]
    fn extract_token_cases() {
        let mut h = HeaderMap::new();
        assert!(extract_token(&h).is_none());
        h.insert(HTTP_AUTHORIZATION_HEADER, "xyz".parse().unwrap());
        assert_eq!(extract_token(&h).as_deref(), Some("xyz"));
    }

    fn sec_ctx(f: impl FnOnce(&mut SecurityContext)) -> SecurityContext {
        let mut c = SecurityContext::default();
        f(&mut c);
        c
    }

    #[test]
    fn secure_call_cases() {
        let e = secure_call(Some(&sec_ctx(|c| c.authentication_error = Some(Error::Other("arbitrary error".into())))), "").unwrap_err();
        assert_eq!(e.to_string(), "arbitrary error");

        let c = sec_ctx(|c| c.preauthenticated_token = Some(Arc::new(token(-3600, &[]))));
        assert_eq!(secure_call(Some(&c), "").unwrap_err().to_string(), "token expired");

        let c = sec_ctx(|c| c.preauthenticated_token = Some(Arc::new(token(3600, &[("eth", "blockNumber")]))));
        assert!(secure_call(Some(&c), "eth_blockNumber").is_ok());
        assert_eq!(secure_call(Some(&c), "eth_someMethod").unwrap_err().to_string(), "eth_someMethod - access denied");

        // a method without a separator is not checked
        let c = sec_ctx(|c| c.preauthenticated_token = Some(Arc::new(token(3600, &[]))));
        assert!(secure_call(Some(&c), "arbitrary method").is_ok());
        assert!(secure_call(None, "x").is_ok());
    }

    #[test]
    fn secure_call_multitenancy() {
        let mut t = token(3600, &[("*", "*")]);
        t.authorities[0].raw = "psi://ps1?self.eoa=0x0".into();
        let mut c = sec_ctx(|c| {
            c.preauthenticated_token = Some(Arc::new(t.clone()));
            c.is_multitenant = true;
        });
        assert_eq!(secure_call(Some(&c), "a_b").unwrap().psi, Some("ps1".into()));
        c.request_psi = Some("PS1".into());
        assert_eq!(secure_call(Some(&c), "a_b").unwrap().psi, Some("PS1".into()));
        c.request_psi = Some("other".into());
        assert_eq!(secure_call(Some(&c), "a_b").unwrap_err().to_string(), "not authorized");
        // none / multiple
        let mut t2 = token(3600, &[("*", "*"), ("*", "*")]);
        t2.authorities[0].raw = "psi://ps1".into();
        t2.authorities[1].raw = "psi://ps2".into();
        assert_eq!(extract_psi_from_token(&t2).unwrap_err().to_string(), "found multiple authorized private state identifiers");
        t2.authorities[1].raw = "rpc://eth_x".into();
        assert_eq!(extract_psi_from_token(&t2).unwrap().0, "ps1");
        t2.authorities[0].raw = "".into();
        assert_eq!(extract_psi_from_token(&t2).unwrap_err().to_string(), "no private state identifiers found");
    }

    #[test]
    fn psi_authorization_matches_go_vectors() {
        let mk = |raw: &str| {
            let mut t = token(3600, &[("*", "*")]);
            t.authorities[0].raw = raw.into();
            t
        };
        let psi = PrivateStateIdentifier("arbitrary.ps1".into());
        assert!(is_psi_authorized(&mk("psi://arbitrary.ps1"), &psi).unwrap());
        assert!(is_psi_authorized(&mk("psi://arbitrary.ps1?node.eoa=0x0"), &psi).unwrap());
        assert!(!is_psi_authorized(&mk("rpc://arbitrary.ps1"), &psi).unwrap());
        assert!(is_psi_authorized(&mk("PSI://ARBITRARY.PS1"), &psi).unwrap());
    }

    #[test]
    fn psi_encoding() {
        assert_eq!(encode_psi(b"32", &"ARBITRARY".into()), b"\"ARBITRARY/32\"");
        assert_eq!(encode_psi(b"32", &"".into()), b"32");
        assert_eq!(decode_psi(Some(b"\"ARBITRARY/1\"")).0, "ARBITRARY");
        for input in ["1", "\"1", "1\"", "\"xyz\""] {
            assert_eq!(decode_psi(Some(input.as_bytes())), PrivateStateIdentifier::default_psi(), "input: {}", input);
        }
        assert_eq!(decode_psi(None), PrivateStateIdentifier::default_psi());
    }

    #[test]
    fn resolve_psi_provider_cases() {
        // These cases run in one test because they touch the process environment.
        std::env::remove_var(ENV_VAR_PRIVATE_STATE_IDENTIFIER);
        for (endpoint, want) in [
            ("http://aritraryhost?PSI=PS1", "PS1"),
            ("https://aritraryhost?PSI=PS2", "PS2"),
            ("ws://aritraryhost?PSI=PS3", "PS3"),
            ("wss://aritraryhost?PSI=PS4", "PS4"),
        ] {
            let ctx = resolve_psi_provider(&Context::background(), endpoint);
            let f = ctx.psi_provider().expect("provider");
            assert_eq!(f(&Context::background()).unwrap().0, want);
        }
        assert!(resolve_psi_provider(&Context::background(), "data/geth.ipc").psi_provider().is_none());
        std::env::set_var(ENV_VAR_PRIVATE_STATE_IDENTIFIER, "ENV_PS1");
        let ctx = resolve_psi_provider(&Context::background(), "http://aritraryhost?PSI=PS1");
        assert_eq!(ctx.psi_provider().unwrap()(&Context::background()).unwrap().0, "ENV_PS1");
        std::env::remove_var(ENV_VAR_PRIVATE_STATE_IDENTIFIER);
        let _ = Duration::from_secs(0);
    }

    #[test]
    fn query_parsing() {
        assert_eq!(query_get(Some("a=1&PSI=x%20y+z&b"), "PSI").as_deref(), Some("x y z"));
        assert_eq!(query_get(Some("a=1;PSI=x"), "PSI"), None);
        assert_eq!(query_get(None, "PSI"), None);
    }
}
