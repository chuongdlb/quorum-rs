//! Port of GoQuorum `multitenancy/`: how to authorize a private state identifier (PSI) of a
//! tenant against the scope granted in a pre-authenticated token.

pub mod gourl;

use quorum_common::slice::contains_all;
use quorum_common::Address;
use quorum_rpc::security::PreAuthenticatedToken;
use quorum_types::PrivateStateIdentifier;

/// `SchemePSI` represents an URL scheme for access scope value
pub const SCHEME_PSI: &str = "psi";
/// `QueryNodeEOA` query parameter captures the node-managed EOA address in the URL-based access scope
pub const QUERY_NODE_EOA: &str = "node.eoa";
/// `QuerySelfEOA` query parameter captures the self-managed EOA address in the URL-based access scope
pub const QUERY_SELF_EOA: &str = "self.eoa";
/// `AnyEOAAddress` represents wild card for EOA address
pub const ANY_EOA_ADDRESS: &str = "0x0";

/// `ErrNotAuthorized`
pub const ERR_NOT_AUTHORIZED: &str = "not authorized";
/// `ErrPSIFoundMultiple`
pub const ERR_PSI_FOUND_MULTIPLE: &str = "found multiple authorized private state identifiers";
/// `ErrPSINotFound`
pub const ERR_PSI_NOT_FOUND: &str = "no private state identifiers found";

/// Go `PrivateStateSecurityAttribute`: the security configuration ask defined for a secure
/// private state.
#[derive(Clone, Debug, Default)]
pub struct PrivateStateSecurityAttribute {
    psi: PrivateStateIdentifier,
    /// the node-managed Externally Owned Account being used to sign transactions impacting the private state
    node_eoa: Option<Address>,
    /// the self-managed Externally Owned Account being used to sign transactions impacting the private state
    self_eoa: Option<Address>,
}

impl PrivateStateSecurityAttribute {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_psi(mut self, psi: PrivateStateIdentifier) -> Self {
        self.psi = psi;
        self
    }

    /// `WithSelfEOAIf` calls `with_self_eoa` if `b` is true, otherwise `with_node_eoa`.
    pub fn with_self_eoa_if(self, b: bool, eoa: Address) -> Self {
        if b {
            self.with_self_eoa(eoa)
        } else {
            self.with_node_eoa(eoa)
        }
    }

    /// Sets the node-managed EOA value and unsets the self-managed EOA value.
    pub fn with_node_eoa(mut self, eoa: Address) -> Self {
        self.node_eoa = Some(eoa);
        self.self_eoa = None;
        self
    }

    /// Sets the self-managed EOA value and unsets the node-managed EOA value.
    pub fn with_self_eoa(mut self, eoa: Address) -> Self {
        self.self_eoa = Some(eoa);
        self.node_eoa = None;
        self
    }
}

impl std::fmt::Display for PrivateStateSecurityAttribute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "psi={} node.eoa={} self.eoa={}", self.psi, to_hex_address(self.node_eoa.as_ref()), to_hex_address(self.self_eoa.as_ref()))
    }
}

/// Go `IsAuthorized`: performs authorization check for security attributes against the granted
/// access inside the pre-authenticated access token.
pub fn is_authorized(auth_token: &PreAuthenticatedToken, sec_attributes: &[&PrivateStateSecurityAttribute]) -> Result<bool, String> {
    for attr in sec_attributes {
        if !is_authorized_one(auth_token, attr)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn is_authorized_one(auth_token: &PreAuthenticatedToken, attr: &PrivateStateSecurityAttribute) -> Result<bool, String> {
    let mut query = gourl::Values::new();
    if attr.node_eoa.is_some() {
        query.insert(QUERY_NODE_EOA.into(), vec![to_hex_address(attr.node_eoa.as_ref())]);
    }
    if attr.self_eoa.is_some() {
        query.insert(QUERY_SELF_EOA.into(), vec![to_hex_address(attr.self_eoa.as_ref())]);
    }
    // construct the request
    let ask_value = gourl::parse(&format!("{}://{}?{}", SCHEME_PSI, attr.psi, gourl::encode(&query)))?;
    // compare the security attribute with the granted list
    for granted in &auth_token.authorities {
        let granted_value = match gourl::parse(&granted.raw) {
            Ok(g) => g,
            Err(_) => continue,
        };
        let is_matched = matches(&ask_value, &granted_value);
        log::debug!("Checking private state access passed={} granted={} ask={}", is_matched, granted_value, ask_value);
        if is_matched {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Go `IsPSIAuthorized`: performs only authorization checks for PSI.
pub fn is_psi_authorized(auth_token: &PreAuthenticatedToken, psi: &PrivateStateIdentifier) -> Result<bool, String> {
    for granted in &auth_token.authorities {
        let granted_value = match gourl::parse(&granted.raw) {
            Ok(g) => g,
            Err(_) => continue,
        };
        // because we care only for PSI so we try to match only PSI
        let is_matched = SCHEME_PSI.eq_ignore_ascii_case(&granted_value.scheme) && psi.to_string().to_lowercase() == granted_value.host.to_lowercase();
        log::debug!("Checking PSI access passed={} granted={} ask={}", is_matched, granted_value, psi);
        if is_matched {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Go `ExtractPSI`: returns a single PSI if found in the granted scope. If there is none or
/// multiple, returns an error.
pub fn extract_psi(auth_token: &PreAuthenticatedToken) -> Result<PrivateStateIdentifier, String> {
    let mut found = false;
    let mut authorized_psi = PrivateStateIdentifier::default();
    for granted in &auth_token.authorities {
        let granted_value = match gourl::parse(&granted.raw) {
            Ok(g) if g.scheme == SCHEME_PSI => g,
            _ => continue,
        };
        let granted_psi = PrivateStateIdentifier(granted_value.host.clone());
        // already captured
        if granted_psi == authorized_psi {
            continue;
        }
        if found {
            return Err(ERR_PSI_FOUND_MULTIPLE.into());
        }
        found = true;
        authorized_psi = granted_psi;
    }
    if !found {
        return Err(ERR_PSI_NOT_FOUND.into());
    }
    Ok(authorized_psi)
}

fn to_hex_address(a: Option<&Address>) -> String {
    match a {
        None => String::new(),
        Some(a) if *a == Address::default() => ANY_EOA_ADDRESS.into(),
        Some(a) => a.hex().to_lowercase(),
    }
}

/// Go `match`.
pub fn matches(ask: &gourl::Url, granted: &gourl::Url) -> bool {
    ask.scheme.eq_ignore_ascii_case(&granted.scheme) && ask.host.to_lowercase() == granted.host.to_lowercase() && match_query(&gourl::query(&ask.raw_query), &gourl::query(&granted.raw_query))
}

fn match_query(ask: &gourl::Values, granted: &gourl::Values) -> bool {
    let get = |v: &gourl::Values, k: &str| v.get(k).cloned().unwrap_or_default();
    match_eoa(&get(granted, QUERY_NODE_EOA), &get(ask, QUERY_NODE_EOA)) || match_eoa(&get(granted, QUERY_SELF_EOA), &get(ask, QUERY_SELF_EOA))
}

fn match_eoa(granted_eoas: &[String], ask_eoas: &[String]) -> bool {
    if granted_eoas.is_empty() || ask_eoas.is_empty() {
        return false;
    }
    let any = [ANY_EOA_ADDRESS.to_string()];
    contains_all(granted_eoas, &[&any[..], ask_eoas])
}

#[cfg(test)]
mod tests;
