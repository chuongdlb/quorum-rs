//! Port of the access-list parts of `core/types/access_list_tx.go` and `gen_access_tuple.go`.

use crate::jsonutil::*;
use quorum_common::{Address, Hash};
use quorum_rlp::{encode_list, Decodable, Encodable, ListDecoder};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// AccessTuple is the element type of an access list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AccessTuple {
    pub address: Address,
    #[serde(rename = "storageKeys")]
    pub storage_keys: Vec<Hash>,
}

impl AccessTuple {
    /// Go `AccessTuple.UnmarshalJSON` (both fields required).
    pub fn from_value(v: &Value) -> Result<Self, String> {
        let o = Obj::new(v, "AccessTuple")?;
        let address = o.address("address")?.ok_or_else(|| o.missing("address"))?;
        let storage_keys = o.hash_list("storageKeys")?.ok_or_else(|| o.missing("storageKeys"))?;
        Ok(AccessTuple { address, storage_keys })
    }
}

impl<'de> Deserialize<'de> for AccessTuple {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Self::from_value(&v).map_err(serde::de::Error::custom)
    }
}

impl Encodable for AccessTuple {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.address.rlp_append(o);
            encode_list(o, |o| {
                for k in &self.storage_keys {
                    k.rlp_append(o);
                }
            });
        });
    }
}

impl Decodable for AccessTuple {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let address = l.next()?;
        let storage_keys = quorum_rlp::decode_vec(l.buf())?;
        l.finish()?;
        Ok(AccessTuple { address, storage_keys })
    }
}

/// AccessList is an EIP-2930 access list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AccessList(pub Vec<AccessTuple>);

impl AccessList {
    /// Go `AccessList.StorageKeys`: the total number of storage keys in the access list.
    pub fn storage_keys(&self) -> usize {
        self.0.iter().map(|t| t.storage_keys.len()).sum()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, AccessTuple> {
        self.0.iter()
    }
}

impl std::ops::Deref for AccessList {
    type Target = Vec<AccessTuple>;
    fn deref(&self) -> &Vec<AccessTuple> {
        &self.0
    }
}

impl From<Vec<AccessTuple>> for AccessList {
    fn from(v: Vec<AccessTuple>) -> Self {
        AccessList(v)
    }
}

impl<'a> IntoIterator for &'a AccessList {
    type Item = &'a AccessTuple;
    type IntoIter = std::slice::Iter<'a, AccessTuple>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'de> Deserialize<'de> for AccessList {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(AccessList(Vec::<AccessTuple>::deserialize(d)?))
    }
}

impl Encodable for AccessList {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        quorum_rlp::encode_slice(out, &self.0);
    }
}

impl Decodable for AccessList {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        Ok(AccessList(quorum_rlp::decode_vec(buf)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_keys_count() {
        let al = AccessList(vec![
            AccessTuple { address: Address([1; 20]), storage_keys: vec![Hash([1; 32]), Hash([2; 32])] },
            AccessTuple { address: Address([2; 20]), storage_keys: vec![] },
            AccessTuple { address: Address([3; 20]), storage_keys: vec![Hash([3; 32])] },
        ]);
        assert_eq!(al.storage_keys(), 3);
        let enc = quorum_rlp::encode(&al);
        let dec: AccessList = quorum_rlp::decode(&enc).unwrap();
        assert_eq!(dec, al);
    }

    #[test]
    fn json_required_fields() {
        let e = serde_json::from_str::<AccessTuple>(r#"{"address":"0x0000000000000000000000000000000000000001"}"#).unwrap_err();
        assert!(e.to_string().starts_with("missing required field 'storageKeys' for AccessTuple"));
        let e = serde_json::from_str::<AccessTuple>(r#"{"storageKeys":[]}"#).unwrap_err();
        assert!(e.to_string().starts_with("missing required field 'address' for AccessTuple"));
        let t: AccessTuple =
            serde_json::from_str(r#"{"address":"0x0000000000000000000000000000000000000001","storageKeys":["0x0000000000000000000000000000000000000000000000000000000000000002"]}"#)
                .unwrap();
        assert_eq!(
            serde_json::to_string(&t).unwrap(),
            r#"{"address":"0x0000000000000000000000000000000000000001","storageKeys":["0x0000000000000000000000000000000000000000000000000000000000000002"]}"#
        );
    }
}
