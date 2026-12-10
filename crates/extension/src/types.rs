//! `extension/types.go`: the record of an extension that is in progress, as it is kept in memory
//! and in `activeExtensions.json`.

use quorum_common::Address;
use serde::{Deserialize, Serialize};

/// Go `ExtensionContract`. The JSON field names, their order and the encoding of the values are
/// Go's (`[]byte` is base64, addresses are lower case `0x` hex), the file is read by the Go node.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionContract {
    #[serde(rename = "contractExtended", default)]
    pub contract_extended: Address,
    #[serde(default)]
    pub initiator: Address,
    #[serde(default)]
    pub recipient: Address,
    #[serde(rename = "managementContractAddress", default)]
    pub management_contract_address: Address,
    #[serde(rename = "recipientPtmKey", default)]
    pub recipient_ptm_key: String,
    /// `[]byte`: base64 (standard, padded) in JSON, `null` for a nil slice
    #[serde(rename = "creationData", default, with = "b64_opt")]
    pub creation_data: Vec<u8>,
}

mod b64_opt {
    use quorum_common::base64;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Vec<u8>, s: S) -> Result<S::Ok, S::Error> {
        // Go: a nil slice is `null`, an empty one `""`; both are an empty Vec here and the
        // service only creates the field from `tx.Data()`, so `null` is used for the empty case
        if v.is_empty() {
            s.serialize_none()
        } else {
            s.serialize_str(&base64::encode_std(v))
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let o: Option<String> = Option::deserialize(d)?;
        match o {
            None => Ok(Vec::new()),
            Some(s) => base64::decode_std(s.as_bytes()).map_err(|e| serde::de::Error::custom(e.to_string())),
        }
    }
}
