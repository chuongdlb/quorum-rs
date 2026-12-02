//! Port of `core/state_transition_pmh_test.go` (a child of `state_transition.rs`: the handler and
//! its API trait are private).

use super::*;
use std::cell::Cell;

struct StubPmhStateTransition {
    snapshot: Cell<i32>,
}

impl PmcStateTransitionApi for StubPmhStateTransition {
    fn set_tx_privacy_metadata(&mut self, _pm: Option<TxPrivacyMetadata>) {}

    fn is_privacy_enhancements_enabled(&self) -> bool {
        true
    }

    fn revert_to_snapshot(&self, val: i32) {
        self.snapshot.set(val);
    }

    fn get_state_privacy_metadata(&self, _addr: &Address) -> Result<Option<StatePrivacyMetadata>, String> {
        Ok(Some(StatePrivacyMetadata { privacy_flag: quorum_types::PRIVACY_FLAG_STATE_VALIDATION, creation_tx_hash: EncryptedPayloadHash::from_bytes(&[1]) }))
    }

    fn calculate_merkle_root(&self) -> Result<Hash, String> {
        Err("Unable to calculate MerkleRoot".to_string())
    }

    fn affected_contracts(&self) -> Vec<Address> {
        Vec::new()
    }
}

#[test]
fn test_private_message_context_verify_with_merkle_root_creation_error() {
    let mut state_transition_api = StubPmhStateTransition { snapshot: Cell::new(0) };

    let mut pmc = PrivateMessageHandler::default();
    let mut h = [0u8; 32];
    h[0] = 1;
    pmc.received_privacy_metadata = Some(ExtraMetadata { ac_merkle_root: Hash(h), privacy_flag: quorum_types::PRIVACY_FLAG_STATE_VALIDATION, ..Default::default() });
    pmc.snapshot = 10;
    let (exit_early, err) = pmc.verify(&mut state_transition_api, None);

    assert!(err.is_some(), "verify must return an error due to the MerkleRoot calculation error");
    assert_eq!(pmc.snapshot, state_transition_api.snapshot.get(), "Revert should have been called");
    assert!(exit_early, "Exit early should be true");
}
