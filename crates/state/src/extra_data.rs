//! Port of `core/state/account_extra_data.go` (Quorum).

use quorum_common::EncryptedPayloadHash;
use quorum_rlp::{append_option, decode_nil, encode_list, Decodable, Encodable, Kind, ListDecoder, RawValue};
use quorum_types::PrivacyFlagType;

/// attached to every private contract account (`state.PrivacyMetadata`).
pub use quorum_vm::privacy::PrivacyMetadata;

pub fn new_state_privacy_metadata(creation_tx_hash: EncryptedPayloadHash, privacy_flag: PrivacyFlagType) -> PrivacyMetadata {
    PrivacyMetadata { creation_tx_hash, privacy_flag }
}

/// RLP of `state.PrivacyMetadata` (`privacyMetadataRLP`): hash, flag, tail.
pub fn encode_privacy_metadata(pm: &PrivacyMetadata) -> Vec<u8> {
    let mut out = Vec::new();
    encode_list(&mut out, |o| {
        pm.creation_tx_hash.rlp_append(o);
        pm.privacy_flag.0.rlp_append(o);
    });
    out
}

pub fn decode_privacy_metadata(b: &[u8]) -> quorum_rlp::Result<PrivacyMetadata> {
    let mut buf = b;
    let mut l = ListDecoder::new(&mut buf)?;
    let creation_tx_hash = l.next::<EncryptedPayloadHash>()?;
    let flag = l.next::<u64>()?;
    // tail: forward compatibility
    let _rest = l.remaining();
    Ok(PrivacyMetadata { creation_tx_hash, privacy_flag: PrivacyFlagType(flag) })
}

/// AccountExtraData is to contain extra data that supplements existing Account data.
/// It is also maintained in a trie to support rollback.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountExtraData {
    /// for privacy enhancements
    pub privacy_metadata: Option<PrivacyMetadata>,
    /// list of public keys managed by the corresponding Tessera (multitenancy).
    pub managed_parties: Vec<String>,
}

impl Encodable for AccountExtraData {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        let (hash, flag) = match &self.privacy_metadata {
            Some(pm) => (Some(pm.creation_tx_hash), Some(pm.privacy_flag.0)),
            None => (None, None),
        };
        encode_list(out, |o| {
            // `rlp:"nil"` pointers: nil is the empty string (both element kinds are strings)
            append_option(o, &hash, Kind::String);
            append_option(o, &flag, Kind::String);
            // []string
            quorum_rlp::encode_slice(o, &self.managed_parties);
        });
    }
}

impl Decodable for AccountExtraData {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        // An empty value decodes as nil, so a flag of 0 (standard private) is read back as
        // nil (and the metadata is dropped), exactly like Go.
        let hash: Option<EncryptedPayloadHash> = decode_nil(l.buf(), Kind::String)?;
        let flag: Option<u64> = decode_nil(l.buf(), Kind::String)?;
        let rest = l.remaining();
        let mut ed = AccountExtraData::default();
        if let (Some(h), Some(f)) = (hash, flag) {
            ed.privacy_metadata = Some(PrivacyMetadata { creation_tx_hash: h, privacy_flag: PrivacyFlagType(f) });
        }
        if !rest.is_empty() {
            // Rest[0]
            let mut r = rest;
            let first = RawValue::rlp_decode(&mut r)?;
            let mut fb = &first.0[..];
            let mp: Vec<String> = quorum_rlp::decode_vec(&mut fb)
                .map_err(|e| quorum_rlp::Error::Custom(format!("fail to decode managedParties with error {}", e)))?;
            // RLP encodes an empty slice and a nil slice identically: default to empty.
            ed.managed_parties = mp;
        }
        Ok(ed)
    }
}
