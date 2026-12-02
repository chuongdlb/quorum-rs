//! Port of `core/types/transaction_marshalling.go`.

use crate::error::Error;
use crate::jsonutil::*;
use crate::transaction::*;
use crate::AccessList;
use quorum_common::hexutil;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

impl Serialize for Transaction {
    /// MarshalJSON marshals as JSON with a hash.
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        // Field order of Go's `txJSON`: type, nonce, gasPrice, gas, value, input, v, r, s, to,
        // chainId, accessList, hash.
        let mut m = s.serialize_map(None)?;
        m.serialize_entry("type", &hexutil::encode_u64(self.tx_type() as u64))?;
        m.serialize_entry("nonce", &hexutil::encode_u64(self.nonce()))?;
        m.serialize_entry("gasPrice", &hexutil::encode_u256(&self.gas_price()))?;
        m.serialize_entry("gas", &hexutil::encode_u64(self.gas()))?;
        m.serialize_entry("value", &hexutil::encode_u256(&self.value()))?;
        m.serialize_entry("input", &hexutil::encode(self.data()))?;
        let (v, r, sv) = self.raw_signature_values();
        m.serialize_entry("v", &hexutil::encode_u256(&v))?;
        m.serialize_entry("r", &hexutil::encode_u256(&r))?;
        m.serialize_entry("s", &hexutil::encode_u256(&sv))?;
        m.serialize_entry("to", &self.to())?;
        if let TxData::AccessList(t) = self.inner() {
            m.serialize_entry("chainId", &hexutil::encode_u256(&t.chain_id))?;
            m.serialize_entry("accessList", &t.access_list)?;
        }
        m.serialize_entry("hash", &self.hash())?;
        m.end()
    }
}

impl Transaction {
    /// Go `Transaction.UnmarshalJSON`.
    pub fn from_json_value(v: &Value) -> Result<Transaction, Error> {
        let o = Obj::new(v, "txJSON").map_err(Error::Msg)?;
        let msg = |s: String| Error::Msg(s);
        let ty = o.hex_u64("type", "hexutil.Uint64").map_err(msg)?.unwrap_or(0);
        let nonce = o.hex_u64("nonce", "hexutil.Uint64").map_err(msg)?;
        let gas_price = o.hex_big("gasPrice").map_err(msg)?;
        let gas = o.hex_u64("gas", "hexutil.Uint64").map_err(msg)?;
        let value = o.hex_big("value").map_err(msg)?;
        let data = o.hex_bytes("input").map_err(msg)?;
        let vv = o.hex_big("v").map_err(msg)?;
        let rr = o.hex_big("r").map_err(msg)?;
        let ss = o.hex_big("s").map_err(msg)?;
        let to = o.address("to").map_err(msg)?;
        let chain_id = o.hex_big("chainId").map_err(msg)?;
        let access_list = match o.array("accessList", "types.AccessList").map_err(msg)? {
            None => None,
            Some(a) => {
                let mut out = Vec::with_capacity(a.len());
                for t in a {
                    out.push(crate::AccessTuple::from_value(t).map_err(msg)?);
                }
                Some(AccessList(out))
            }
        };
        let missing = |f: &str| Error::Msg(format!("missing required field '{f}' in transaction"));

        match ty {
            LEGACY_TX_TYPE_U64 => {
                let mut itx = LegacyTx::default();
                if let Some(to) = to {
                    itx.to = Some(to);
                }
                itx.nonce = nonce.ok_or_else(|| missing("nonce"))?;
                itx.gas_price = gas_price.ok_or_else(|| missing("gasPrice"))?;
                itx.gas = gas.ok_or_else(|| missing("gas"))?;
                itx.value = value.ok_or_else(|| missing("value"))?;
                itx.data = data.ok_or_else(|| missing("input"))?;
                itx.v = vv.ok_or_else(|| missing("v"))?;
                itx.r = rr.ok_or_else(|| missing("r"))?;
                itx.s = ss.ok_or_else(|| missing("s"))?;
                let with_signature = !itx.v.is_zero() || !itx.r.is_zero() || !itx.s.is_zero();
                if with_signature {
                    sanity_check_signature(&itx.v, &itx.r, &itx.s, true)?;
                }
                Ok(Transaction::new_decoded(TxData::Legacy(itx)))
            }
            ACCESS_LIST_TX_TYPE_U64 => {
                let mut itx = AccessListTx::default();
                // Access list is optional for now.
                if let Some(al) = access_list {
                    itx.access_list = al;
                }
                itx.chain_id = chain_id.ok_or_else(|| missing("chainId"))?;
                if let Some(to) = to {
                    itx.to = Some(to);
                }
                itx.nonce = nonce.ok_or_else(|| missing("nonce"))?;
                itx.gas_price = gas_price.ok_or_else(|| missing("gasPrice"))?;
                itx.gas = gas.ok_or_else(|| missing("gas"))?;
                itx.value = value.ok_or_else(|| missing("value"))?;
                itx.data = data.ok_or_else(|| missing("input"))?;
                itx.v = vv.ok_or_else(|| missing("v"))?;
                itx.r = rr.ok_or_else(|| missing("r"))?;
                itx.s = ss.ok_or_else(|| missing("s"))?;
                let with_signature = !itx.v.is_zero() || !itx.r.is_zero() || !itx.s.is_zero();
                if with_signature {
                    sanity_check_signature(&itx.v, &itx.r, &itx.s, false)?;
                }
                Ok(Transaction::new_decoded(TxData::AccessList(itx)))
            }
            _ => Err(Error::TxTypeNotSupported),
        }
    }
}

const LEGACY_TX_TYPE_U64: u64 = LEGACY_TX_TYPE as u64;
const ACCESS_LIST_TX_TYPE_U64: u64 = ACCESS_LIST_TX_TYPE as u64;

impl<'de> Deserialize<'de> for Transaction {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Transaction::from_json_value(&v).map_err(serde::de::Error::custom)
    }
}
