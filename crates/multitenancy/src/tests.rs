//! Port of `multitenancy/authorization_test.go`.

use super::*;
use quorum_rpc::security::{GrantedAuthority, PreAuthenticatedToken};

fn to_token(granted: &[&str]) -> PreAuthenticatedToken {
    PreAuthenticatedToken { authorities: granted.iter().map(|g| GrantedAuthority { raw: g.to_string(), ..Default::default() }).collect(), ..Default::default() }
}

fn m(ask: &str, granted: &str) -> bool {
    matches(&gourl::parse(ask).unwrap(), &gourl::parse(granted).unwrap())
}

#[test]
fn match_cases() {
    assert!(m("psi://arbitrary.psi1?node.eoa=0xaaa", "psi://arbitrary.psi1?node.eoa=0xaaa")); // typical
    assert!(!m("psi://arbitrary.psi1", "psi://arbitrary.psi1")); // no EOA
    assert!(!m("psi://arbitrary.psi1", "psi://arbitrary.psi1?node.eoa=0xaaa")); // ask with no EOA
    assert!(!m("psi://arbitrary.psi1?node.eoa=0xaaa", "psi://arbitrary.psi1")); // grant with no EOA
    assert!(!m("psi://arbitrary.psi1?self.eoa=0xaaa", "psi://arbitrary.psi1?node.eoa=0xaaa")); // different EOA kind
    assert!(!m("psi://arbitrary.psi1?node.eoa=0xaaa&node.eoa=0xbbb", "psi://arbitrary.psi1?node.eoa=0xaaa")); // ask multiple
    assert!(m("psi://arbitrary.psi1?self.eoa=0xaaa&self.eoa=0xbbb", "psi://arbitrary.psi1?node.eoa=0x111&self.eoa=0xaaa&self.eoa=0xbbb&self.eoa=0xccc")); // grant multiple
    assert!(m("psi://arbitrary.psi1?node.eoa=0xaaa&node.eoa=0xbbb", "psi://arbitrary.psi1?node.eoa=0x0")); // wildcard
    assert!(!m("psi://arbitrary.psi1?node.eoa=0xaaa&node.eoa=0xbbb", "rpc://eth_sendTransaction")); // different scheme
    assert!(!m("psi://arbitrary.psi2?node.eoa=0xaaa&node.eoa=0xbbb", "psi://arbitrary.psi1?node.eoa=0x0")); // different psi
    assert!(!m("psi://arbitrary.psi2", "psi://arbitrary.psi1")); // different psi, no EOA
}

#[test]
fn authorize_psi() {
    let cases: [(&str, &str, &str, bool); 3] = [
        ("Granting PSI with no EOA", "psi://arbitrary.ps1", "arbitrary.ps1", true),
        ("Granting PSI with EOA", "psi://arbitrary.ps1?node.eoa=0x0", "arbitrary.ps1", true),
        ("Different scheme", "rpc://arbitrary.ps1", "arbitrary.ps1", false),
    ];
    for (msg, granted, ask, expected) in cases {
        assert_eq!(is_psi_authorized(&to_token(&[granted]), &PrivateStateIdentifier::from(ask)).unwrap(), expected, "{}", msg);
    }
}

fn addr(s: &str) -> Address {
    Address::from_hex(s)
}

/// Go `common.StringToAddress`: the bytes of the string, right-aligned.
fn string_to_address(s: &str) -> Address {
    Address::from_slice(s.as_bytes())
}

#[test]
fn authorize() {
    let psi = || PrivateStateSecurityAttribute::new().with_psi("arbitrary.ps1".into());
    let cases: Vec<(&str, &str, PrivateStateSecurityAttribute, bool)> = vec![
        ("Granting PSI with no EOA", "psi://arbitrary.ps1", psi().with_node_eoa(addr("0x000000000000000000000000000000000000aaaa")), false),
        ("Granted with default wild card EOA, inadequate ask", "psi://arbitrary.ps1", psi(), false),
        ("Node-managed: Granted with wild card EOA, ask for specific", "psi://arbitrary.ps1?node.eoa=0x0&self.eoa=0x000000000000000000000000000000000000aaaa", psi().with_node_eoa(string_to_address("0xc")), true),
        ("Different EOA grant", "psi://arbitrary.ps1?self.eoa=0x000000000000000000000000000000000000aaaa", psi().with_node_eoa(string_to_address("0xc")), false),
        ("Self-managed: Granted with wild card EOA, ask for specific", "psi://arbitrary.ps1?self.eoa=0x0", psi().with_self_eoa(string_to_address("0xc")), true),
        ("Not granted to a PSI", "psi://arbitrary.ps2?node.eoa=0x0&self.eoa=0x0", psi().with_node_eoa(string_to_address("arbitrary")), false),
    ];
    for (msg, granted, ask, expected) in cases {
        assert_eq!(is_authorized(&to_token(&[granted]), &[&ask]).unwrap(), expected, "{}", msg);
    }
}

#[test]
fn extract_psi_typical() {
    let psi = extract_psi(&to_token(&["psi://arbitrary.psi1", "psi://arbitrary.psi1?node.eoa=0x0", "rpc://eth_call"])).unwrap();
    assert_eq!(psi, PrivateStateIdentifier::from("arbitrary.psi1"));
}

#[test]
fn extract_psi_not_found() {
    assert_eq!(extract_psi(&to_token(&["rpc://eth_call"])).unwrap_err(), ERR_PSI_NOT_FOUND);
}

#[test]
fn extract_psi_found_multiple() {
    assert_eq!(extract_psi(&to_token(&["psi://arbitrary.psi1", "psi://arbitrary.psi2", "psi://arbitrary.psi3"])).unwrap_err(), ERR_PSI_FOUND_MULTIPLE);
}

#[test]
fn attribute_string() {
    let a = PrivateStateSecurityAttribute::new().with_psi("p".into()).with_node_eoa(Address::default());
    assert_eq!(a.to_string(), "psi=p node.eoa=0x0 self.eoa=");
    let a = PrivateStateSecurityAttribute::new().with_psi("p".into()).with_self_eoa_if(true, addr("0x00000000000000000000000000000000000000AA"));
    assert_eq!(a.to_string(), "psi=p node.eoa= self.eoa=0x00000000000000000000000000000000000000aa");
}

#[test]
fn url_parse_go_semantics() {
    let u = gourl::parse("PSI://Host.Name?node.eoa=0x1#frag").unwrap();
    assert_eq!((u.scheme.as_str(), u.host.as_str(), u.raw_query.as_str(), u.fragment.as_str()), ("psi", "Host.Name", "node.eoa=0x1", "frag"));
    assert!(gourl::parse("psi://ho st").is_err());
    assert!(gourl::parse("psi://host:port").is_err());
    assert!(gourl::parse("://x").is_err());
    assert!(gourl::parse("psi://host/%zz").is_err());
    assert_eq!(gourl::parse("rpc:eth_call").unwrap().opaque, "eth_call");
    let q = gourl::query("a=1&a=2&b=%41+c&;x=1&c");
    assert_eq!(q["a"], vec!["1", "2"]);
    assert_eq!(q["b"], vec!["A c"]);
    assert_eq!(q["c"], vec![""]);
    assert!(!q.contains_key("x"));
}
