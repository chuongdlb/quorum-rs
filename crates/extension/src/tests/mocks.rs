//! The `mockPrivateTransactionManager` and `mockPSMR` of the Go tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use quorum_common::{DecryptRequest, EncryptedPayloadHash};
use quorum_core::mps::{PrivateStateMetadata, PrivateStateMetadataResolver};
use quorum_private::engine::{ExtraMetadata, Feature, PrivacyGroup, PtmError};
use quorum_private::PrivateTransactionManager;
use quorum_types::PrivateStateIdentifier;

pub type ReceiveResult = Result<(String, Vec<String>, Option<Vec<u8>>, Option<ExtraMetadata>), PtmError>;

/// The results of `Receive`, `IsSender` and `DecryptPayload` are set by the tests; everything
/// else is "not in use" as in Go (`notinuse.PrivateTransactionManager` returns an error).
#[derive(Default)]
pub struct MockPtm {
    pub receive: Mutex<Option<ReceiveResult>>,
    /// answers by hash, used before `receive` when present
    pub receive_by_hash: Mutex<HashMap<EncryptedPayloadHash, ReceiveResult>>,
    pub is_sender: Mutex<Option<Result<bool, PtmError>>>,
    pub decrypt: Mutex<Option<Result<(Vec<u8>, ExtraMetadata), PtmError>>>,
}

fn not_in_use<T>() -> Result<T, PtmError> {
    Err(PtmError::new("not in use"))
}

impl MockPtm {
    pub fn new() -> Arc<MockPtm> {
        Arc::new(MockPtm::default())
    }
    pub fn with_receive(self: Arc<Self>, r: ReceiveResult) -> Arc<Self> {
        *self.receive.lock().unwrap() = Some(r);
        self
    }
    pub fn with_is_sender(self: Arc<Self>, r: Result<bool, PtmError>) -> Arc<Self> {
        *self.is_sender.lock().unwrap() = Some(r);
        self
    }
    pub fn with_decrypt(self: Arc<Self>, r: Result<Vec<u8>, PtmError>) -> Arc<Self> {
        *self.decrypt.lock().unwrap() = Some(r.map(|d| (d, ExtraMetadata::default())));
        self
    }
}

impl PrivateTransactionManager for MockPtm {
    fn name(&self) -> String {
        "mock".into()
    }
    fn has_feature(&self, _f: Feature) -> bool {
        false
    }
    fn send(&self, _d: &[u8], _f: &str, _t: &[String], _e: &ExtraMetadata) -> Result<(String, Vec<String>, EncryptedPayloadHash), PtmError> {
        not_in_use()
    }
    fn store_raw(&self, _d: &[u8], _f: &str) -> Result<EncryptedPayloadHash, PtmError> {
        not_in_use()
    }
    fn send_signed_tx(&self, _d: &EncryptedPayloadHash, _t: &[String], _e: &ExtraMetadata) -> Result<(String, Vec<String>, Vec<u8>), PtmError> {
        not_in_use()
    }
    fn receive(&self, d: &EncryptedPayloadHash) -> ReceiveResult {
        if let Some(r) = self.receive_by_hash.lock().unwrap().get(d) {
            return r.clone();
        }
        self.receive.lock().unwrap().clone().expect("Receive not set")
    }
    fn receive_raw(&self, _d: &EncryptedPayloadHash) -> Result<(Option<Vec<u8>>, String, Option<ExtraMetadata>), PtmError> {
        not_in_use()
    }
    fn is_sender(&self, _h: &EncryptedPayloadHash) -> Result<bool, PtmError> {
        self.is_sender.lock().unwrap().clone().expect("IsSender not set")
    }
    fn get_participants(&self, _h: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        not_in_use()
    }
    fn get_mandatory(&self, _h: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        not_in_use()
    }
    fn encrypt_payload(&self, _d: &[u8], _f: &str, _t: &[String], _e: &ExtraMetadata) -> Result<Vec<u8>, PtmError> {
        not_in_use()
    }
    fn decrypt_payload(&self, _p: &DecryptRequest) -> Result<(Vec<u8>, ExtraMetadata), PtmError> {
        self.decrypt.lock().unwrap().clone().expect("DecryptPayload not set")
    }
    fn groups(&self) -> Result<Vec<PrivacyGroup>, PtmError> {
        not_in_use()
    }
}

/// `mockPSMR`: `ResolveForManagedParty` answers a fixed value.
pub struct MockPsmr {
    pub resolved: Result<Arc<PrivateStateMetadata>, String>,
}

impl PrivateStateMetadataResolver for MockPsmr {
    fn resolve_for_managed_party(&self, _managed_party: &str) -> Result<Arc<PrivateStateMetadata>, String> {
        self.resolved.clone()
    }
    fn resolve_for_user_context(&self, _psi: Option<&PrivateStateIdentifier>) -> Result<Arc<PrivateStateMetadata>, String> {
        unimplemented!("not used by the extension handler tests")
    }
    fn psis(&self) -> Vec<PrivateStateIdentifier> {
        Vec::new()
    }
    fn not_include_any(&self, _psm: &PrivateStateMetadata, _managed_parties: &[String]) -> bool {
        false
    }
}
