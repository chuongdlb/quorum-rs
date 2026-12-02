//! The `UuidIsOwn` tests of `state_setter_test.go`.

use std::sync::Arc;

use quorum_core::mps::{PrivateStateMetadata, PrivateStateType};
use quorum_private::engine::PtmError;
use quorum_types::PrivateStateIdentifier;

use super::mocks::{MockPsmr, MockPtm};
use super::state_set::addr2;
use crate::privacy_extension::ExtensionHandler;

fn psm(id: &str) -> Arc<PrivateStateMetadata> {
    Arc::new(PrivateStateMetadata::new(PrivateStateIdentifier(id.to_string()), "", "", PrivateStateType::Resident, Vec::new()))
}

fn handler(ptm: Arc<MockPtm>, psmr_id: Option<&str>) -> ExtensionHandler {
    let h = ExtensionHandler::new(ptm);
    if let Some(id) = psmr_id {
        h.set_psmr(Arc::new(MockPsmr { resolved: Ok(psm(id)) }));
    }
    h
}

fn psi(s: &str) -> PrivateStateIdentifier {
    PrivateStateIdentifier(s.to_string())
}

const DATA: &[u8] = br#"{"somedata": "val"}"#;

#[test]
fn uuid_is_own_empty_uuid() {
    let h = handler(MockPtm::new(), None);
    assert!(!h.uuid_is_own(&addr2(), "", &PrivateStateIdentifier::default_psi()));
}

#[test]
fn uuid_is_own_is_sender_is_false() {
    let h = handler(MockPtm::new().with_is_sender(Ok(false)), None);
    assert!(!h.uuid_is_own(&addr2(), "0xabcd", &PrivateStateIdentifier::default_psi()));
}

#[test]
fn uuid_is_own_is_sender_error() {
    let h = handler(MockPtm::new().with_is_sender(Err(PtmError::new("boom"))), None);
    assert!(!h.uuid_is_own(&addr2(), "0xabcd", &PrivateStateIdentifier::default_psi()));
}

#[test]
fn uuid_is_own_wrong_psi_fails() {
    let ptm = MockPtm::new().with_is_sender(Ok(true)).with_receive(Ok(("psi1".into(), vec![], Some(vec![]), None)));
    let h = handler(ptm, Some("psi1"));
    assert!(!h.uuid_is_own(&addr2(), "0xabcd", &psi("other")));
}

#[test]
fn uuid_is_own_decrypt_payload_fails() {
    let ptm = MockPtm::new()
        .with_is_sender(Ok(true))
        .with_receive(Ok(("psi1".into(), vec![], Some(DATA.to_vec()), None)))
        .with_decrypt(Err(PtmError::new("test error")));
    let h = handler(ptm, Some("psi1"));
    assert!(!h.uuid_is_own(&addr2(), "0xabcd", &psi("psi1")));
}

#[test]
fn uuid_is_own_address_doesnt_match() {
    let ptm = MockPtm::new()
        .with_is_sender(Ok(true))
        .with_receive(Ok(("psi1".into(), vec![], Some(DATA.to_vec()), None)))
        .with_decrypt(Ok(b"unknown".to_vec()));
    let h = handler(ptm, Some("psi1"));
    assert!(!h.uuid_is_own(&addr2(), "0xabcd", &psi("psi1")));
}

#[test]
fn uuid_is_own_address_matches() {
    let ptm = MockPtm::new()
        .with_is_sender(Ok(true))
        .with_receive(Ok(("psi1".into(), vec![], Some(DATA.to_vec()), None)))
        .with_decrypt(Ok(addr2().0.to_vec()));
    let h = handler(ptm, Some("psi1"));
    assert!(h.uuid_is_own(&addr2(), "0xabcd", &psi("psi1")));
}

#[test]
fn uuid_is_own_private_psmr_succeeds() {
    let ptm = MockPtm::new()
        .with_is_sender(Ok(true))
        .with_receive(Ok(("psi1, private".into(), vec![], Some(DATA.to_vec()), None)))
        .with_decrypt(Ok(addr2().0.to_vec()));
    let h = handler(ptm, Some("private"));
    assert!(h.uuid_is_own(&addr2(), "0xabcd", &PrivateStateIdentifier::default_psi()));
}

/// The decrypt error of Go is only logged: an empty answer then fails the address comparison.
#[test]
fn uuid_is_own_receive_error() {
    let ptm = MockPtm::new().with_is_sender(Ok(true)).with_receive(Err(PtmError::new("not found")));
    let h = handler(ptm, Some("psi1"));
    assert!(!h.uuid_is_own(&addr2(), "0xabcd", &psi("psi1")));
}
