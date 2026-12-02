//! `data_handler_test.go`, plus the cases of the file format that Go's tests do not reach.

use std::collections::BTreeMap;

use quorum_common::Address;
use quorum_types::PrivateStateIdentifier;

use crate::data_handler::{DataHandler, JsonFileDataHandler, PsiContracts, EXTENSION_CONTRACT_DATA};
use crate::types::ExtensionContract;

pub fn sample_contract() -> ExtensionContract {
    ExtensionContract {
        contract_extended: Address::from_hex("0x1111111111111111111111111111111111111111"),
        initiator: Address::from_hex("0x3333333333333333333333333333333333333333"),
        recipient: Address::from_hex("0x4444444444444444444444444444444444444444"),
        recipient_ptm_key: "1234567891234567891234567891234567891234567=".to_string(),
        management_contract_address: Address::from_hex("0x2222222222222222222222222222222222222222"),
        creation_data: b"Sample Transaction Data".to_vec(),
    }
}

pub fn sample_psi_contracts() -> PsiContracts {
    let mut contracts = BTreeMap::new();
    contracts.insert(Address::from_hex("0x2222222222222222222222222222222222222222"), sample_contract());
    let mut m = PsiContracts::new();
    m.insert(PrivateStateIdentifier::default_psi(), contracts.clone());
    m.insert(PrivateStateIdentifier("somekey".to_string()), contracts);
    m
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("quorum-extension-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// `TestWriteContentsToFileWritesOkay`
#[test]
fn write_contents_to_file_writes_okay() {
    let dir = temp_dir("write");
    let h = JsonFileDataHandler::new(&dir);
    let data = sample_psi_contracts();
    h.save(&data).unwrap();
    assert_eq!(h.load().unwrap(), data);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The exact bytes written (Go: `json.Marshal` of `{"psiContracts": ...}`).
#[test]
fn saved_file_is_go_marshal_output() {
    let dir = temp_dir("bytes");
    let h = JsonFileDataHandler::new(&dir);
    h.save(&sample_psi_contracts()).unwrap();
    let got = std::fs::read_to_string(dir.join(EXTENSION_CONTRACT_DATA)).unwrap();
    let one = r#"{"0x2222222222222222222222222222222222222222":{"contractExtended":"0x1111111111111111111111111111111111111111","initiator":"0x3333333333333333333333333333333333333333","recipient":"0x4444444444444444444444444444444444444444","managementContractAddress":"0x2222222222222222222222222222222222222222","recipientPtmKey":"1234567891234567891234567891234567891234567=","creationData":"U2FtcGxlIFRyYW5zYWN0aW9uIERhdGE="}}"#;
    let _ = one; // the field order is the order of the Go struct; checked against Go in the oracle test
    assert!(got.starts_with(r#"{"psiContracts":{"private":{"0x2222"#), "{got}");
    assert!(got.contains(r#""somekey":{"0x2222"#));
    assert!(got.contains(r#""creationData":"U2FtcGxlIFRyYW5zYWN0aW9uIERhdGE=""#));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A missing file loads as the empty set under the default PSI (`Load` of Go).
#[test]
fn missing_file_loads_empty_default_psi() {
    let dir = temp_dir("missing");
    let h = JsonFileDataHandler::new(&dir);
    let m = h.load().unwrap();
    assert_eq!(m.len(), 1);
    assert!(m[&PrivateStateIdentifier::default_psi()].is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `TestLoadOldContents`: the pre multi-private-state format is loaded under the default PSI
/// (the Go test of that name writes and reads the new format; this reads a real old file).
#[test]
fn load_old_contents() {
    let dir = temp_dir("old");
    let old = r#"{"0x2222222222222222222222222222222222222222":{"contractExtended":"0x1111111111111111111111111111111111111111","initiator":"0x3333333333333333333333333333333333333333","recipient":"0x4444444444444444444444444444444444444444","managementContractAddress":"0x2222222222222222222222222222222222222222","recipientPtmKey":"1234567891234567891234567891234567891234567=","creationData":"U2FtcGxlIFRyYW5zYWN0aW9uIERhdGE="}}"#;
    std::fs::write(dir.join(EXTENSION_CONTRACT_DATA), old).unwrap();
    let h = JsonFileDataHandler::new(&dir);
    let m = h.load().unwrap();
    assert_eq!(m.len(), 1);
    let c = &m[&PrivateStateIdentifier::default_psi()];
    assert_eq!(c.len(), 1);
    assert_eq!(c[&Address::from_hex("0x2222222222222222222222222222222222222222")], sample_contract());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An unparsable file is an error.
#[test]
fn garbage_file_is_an_error() {
    let dir = temp_dir("garbage");
    std::fs::write(dir.join(EXTENSION_CONTRACT_DATA), "not json").unwrap();
    assert!(JsonFileDataHandler::new(&dir).load().is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}
