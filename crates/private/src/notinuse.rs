//! Port of `private/engine/notinuse`.

use crate::engine::*;
use crate::PrivateTransactionManager as Ptm;
use quorum_common::{DecryptRequest, EncryptedPayloadHash};

/// Go `ErrPrivateTxManagerNotInUse` of this package.
pub fn err_private_tx_manager_not_in_use() -> PtmError {
    PtmError::new("private transaction manager is not in use")
}

/// Go `notinuse.PrivateTransactionManager`.
#[derive(Clone, Copy, Debug, Default)]
pub struct PrivateTransactionManager;

impl Ptm for PrivateTransactionManager {
    fn is_sender(&self, _: &EncryptedPayloadHash) -> Result<bool, PtmError> {
        panic!("implement me")
    }

    fn groups(&self) -> Result<Vec<PrivacyGroup>, PtmError> {
        panic!("implement me")
    }

    fn get_participants(&self, _: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        panic!("implement me")
    }

    fn get_mandatory(&self, _: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        panic!("implement me")
    }

    fn send(&self, _: &[u8], _: &str, _: &[String], _: &ExtraMetadata) -> Result<(String, Vec<String>, EncryptedPayloadHash), PtmError> {
        Err(err_private_tx_manager_not_in_use())
    }

    fn encrypt_payload(&self, _: &[u8], _: &str, _: &[String], _: &ExtraMetadata) -> Result<Vec<u8>, PtmError> {
        Err(err_private_tx_manager_not_in_use())
    }

    fn decrypt_payload(&self, _: &DecryptRequest) -> Result<(Vec<u8>, ExtraMetadata), PtmError> {
        Err(err_private_tx_manager_not_supported())
    }

    fn store_raw(&self, _: &[u8], _: &str) -> Result<EncryptedPayloadHash, PtmError> {
        Err(err_private_tx_manager_not_in_use())
    }

    fn send_signed_tx(&self, _: &EncryptedPayloadHash, _: &[String], _: &ExtraMetadata) -> Result<(String, Vec<String>, Vec<u8>), PtmError> {
        Err(err_private_tx_manager_not_in_use())
    }

    fn receive(&self, _: &EncryptedPayloadHash) -> Result<(String, Vec<String>, Option<Vec<u8>>, Option<ExtraMetadata>), PtmError> {
        Ok((String::new(), vec![], None, None))
    }

    fn receive_raw(&self, _: &EncryptedPayloadHash) -> Result<(Option<Vec<u8>>, String, Option<ExtraMetadata>), PtmError> {
        Err(err_private_tx_manager_not_in_use())
    }

    fn name(&self) -> String {
        "NotInUse".into()
    }

    fn has_feature(&self, _: Feature) -> bool {
        false
    }
}

/// Go `DBUpgradePrivateTransactionManager`: the not-in-use manager used while upgrading the
/// private state database.
#[derive(Clone, Copy, Debug, Default)]
pub struct DbUpgradePrivateTransactionManager(pub PrivateTransactionManager);

impl Ptm for DbUpgradePrivateTransactionManager {
    fn groups(&self) -> Result<Vec<PrivacyGroup>, PtmError> {
        Ok(vec![PrivacyGroup { type_: "resident".into(), name: "private".into(), privacy_group_id: "private".into(), description: "default resident group".into(), from: String::new(), members: None }])
    }

    fn name(&self) -> String {
        "dbupgrade".into()
    }

    fn has_feature(&self, f: Feature) -> bool {
        f == MULTIPLE_PRIVATE_STATES
    }

    fn is_sender(&self, h: &EncryptedPayloadHash) -> Result<bool, PtmError> {
        self.0.is_sender(h)
    }

    fn get_participants(&self, h: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        self.0.get_participants(h)
    }

    fn get_mandatory(&self, h: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        self.0.get_mandatory(h)
    }

    fn send(&self, d: &[u8], f: &str, t: &[String], e: &ExtraMetadata) -> Result<(String, Vec<String>, EncryptedPayloadHash), PtmError> {
        self.0.send(d, f, t, e)
    }

    fn encrypt_payload(&self, d: &[u8], f: &str, t: &[String], e: &ExtraMetadata) -> Result<Vec<u8>, PtmError> {
        self.0.encrypt_payload(d, f, t, e)
    }

    fn decrypt_payload(&self, p: &DecryptRequest) -> Result<(Vec<u8>, ExtraMetadata), PtmError> {
        self.0.decrypt_payload(p)
    }

    fn store_raw(&self, d: &[u8], f: &str) -> Result<EncryptedPayloadHash, PtmError> {
        self.0.store_raw(d, f)
    }

    fn send_signed_tx(&self, d: &EncryptedPayloadHash, t: &[String], e: &ExtraMetadata) -> Result<(String, Vec<String>, Vec<u8>), PtmError> {
        self.0.send_signed_tx(d, t, e)
    }

    fn receive(&self, d: &EncryptedPayloadHash) -> Result<(String, Vec<String>, Option<Vec<u8>>, Option<ExtraMetadata>), PtmError> {
        self.0.receive(d)
    }

    fn receive_raw(&self, d: &EncryptedPayloadHash) -> Result<(Option<Vec<u8>>, String, Option<ExtraMetadata>), PtmError> {
        self.0.receive_raw(d)
    }
}
