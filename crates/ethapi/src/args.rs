//! The argument structs of the API (Go `internal/ethapi/api.go`): `CallArgs`,
//! `StateOverride`, `SendTxArgs`, `PrivateTxArgs`, `SendRawTxArgs`, `AsyncSendTxArgs` and the
//! result structs `SignTransactionResult`, `accessListResult`.

use crate::goargs;
use quorum_common::hexutil::{Big, Uint64};
use quorum_common::{Address, Bytes, Hash, U256};
use quorum_rpc::RpcArg;
use quorum_types::{AccessList, PrivacyFlagType, Transaction};
use serde::Serialize;
use std::collections::BTreeMap;

/// An `*types.AccessList` argument.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct AccessListArg(pub AccessList);

impl RpcArg for AccessListArg {
    fn decode(raw: &[u8]) -> Result<Self, String> {
        quorum_rpc::args::decode_serde::<AccessList>(raw, "types.AccessList").map(AccessListArg)
    }
    fn go_type() -> String {
        "types.AccessList".into()
    }
}

/// The `big.Int` of a `*hexutil.Big`, saturated to 256 bits (the EVM's word size).
pub fn big_to_u256(b: &Big) -> U256 {
    b.to_u256().unwrap_or(U256::MAX)
}

/// `CallArgs` represents the arguments for a call.
#[derive(Clone, Debug, Default, Serialize)]
pub struct CallArgs {
    pub from: Option<Address>,
    pub to: Option<Address>,
    pub gas: Option<Uint64>,
    #[serde(rename = "gasPrice")]
    pub gas_price: Option<Big>,
    pub value: Option<Big>,
    pub data: Option<Bytes>,
    #[serde(rename = "accessList")]
    pub access_list: Option<AccessListArg>,
}

impl RpcArg for CallArgs {
    fn decode(raw: &[u8]) -> Result<Self, String> {
        let mut a = CallArgs::default();
        let Some(mut o) = goargs::open(raw, "ethapi.CallArgs")? else { return Ok(a) };
        a.from = o.get("from", true)?;
        a.to = o.get("to", true)?;
        a.gas = o.get("gas", true)?;
        a.gas_price = o.get("gasPrice", true)?;
        a.value = o.get("value", true)?;
        a.data = o.get("data", true)?;
        a.access_list = o.get("accessList", true)?;
        o.finish()?;
        Ok(a)
    }
    fn go_type() -> String {
        "ethapi.CallArgs".into()
    }
}

/// `OverrideAccount` indicates the overriding fields of account during the execution of a
/// message call.
#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct OverrideAccount {
    pub nonce: Option<Uint64>,
    pub code: Option<Bytes>,
    pub balance: Option<Big>,
    pub state: Option<BTreeMap<Hash, Hash>>,
    #[serde(rename = "stateDiff")]
    pub state_diff: Option<BTreeMap<Hash, Hash>>,
}

/// `StateOverride` is the collection of overridden accounts. (Quorum's `DoCall` does not apply
/// it: the call is commented out in Go.)
#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct StateOverride(pub BTreeMap<Address, OverrideAccount>);

quorum_rpc::rpc_arg_serde!(StateOverride, "ethapi.StateOverride");

/// Go `PrivateTxArgs`: additional arguments used in private transactions.
#[derive(Clone, Debug, Default, Serialize)]
pub struct PrivateTxArgs {
    /// PrivateFrom is the public key of the sending party.
    #[serde(rename = "privateFrom")]
    pub private_from: String,
    /// PrivateFor is the list of public keys of the parties of the transaction (`nil` for a
    /// public transaction).
    #[serde(rename = "privateFor")]
    pub private_for: Option<Vec<String>>,
    #[serde(rename = "restriction")]
    pub private_tx_type: String,
    #[serde(rename = "privacyFlag", serialize_with = "ser_flag")]
    pub privacy_flag: PrivacyFlagType,
    #[serde(rename = "mandatoryFor")]
    pub mandatory_recipients: Vec<String>,
}

pub fn ser_flag<S: serde::Serializer>(v: &PrivacyFlagType, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_u64(v.0)
}

impl PrivateTxArgs {
    fn read(&mut self, o: &mut goargs::StructArgs) -> Result<(), String> {
        if let Some(v) = o.get::<String>("privateFrom", false)? {
            self.private_from = v;
        }
        // a `null` resets the slice to nil
        self.private_for = o.get::<Vec<String>>("privateFor", false)?.or(self.private_for.take());
        if let Some(v) = o.get::<String>("restriction", false)? {
            self.private_tx_type = v;
        }
        if let Some(v) = o.get_as::<u64>("privacyFlag", false, Some("engine.PrivacyFlagType"))? {
            self.privacy_flag = PrivacyFlagType(v);
        }
        if let Some(v) = o.get::<Vec<String>>("mandatoryFor", false)? {
            self.mandatory_recipients = v;
        }
        Ok(())
    }
}

/// `SendRawTxArgs` represents the arguments to submit a new signed private transaction into
/// the transaction pool.
#[derive(Clone, Debug, Default, Serialize)]
pub struct SendRawTxArgs {
    #[serde(flatten)]
    pub private: PrivateTxArgs,
}

impl RpcArg for SendRawTxArgs {
    fn decode(raw: &[u8]) -> Result<Self, String> {
        let mut a = SendRawTxArgs::default();
        let Some(mut o) = goargs::open(raw, "ethapi.SendRawTxArgs")? else { return Ok(a) };
        a.private.read(&mut o)?;
        o.finish()?;
        Ok(a)
    }
    fn go_type() -> String {
        "ethapi.SendRawTxArgs".into()
    }
}

/// `SendTxArgs` represents the arguments to submit a new transaction into the transaction
/// pool.
#[derive(Clone, Debug, Default, Serialize)]
pub struct SendTxArgs {
    #[serde(flatten)]
    pub private: PrivateTxArgs,

    pub from: Address,
    pub to: Option<Address>,
    pub gas: Option<Uint64>,
    #[serde(rename = "gasPrice")]
    pub gas_price: Option<Big>,
    pub value: Option<Big>,
    pub nonce: Option<Uint64>,
    // We accept "data" and "input" for backwards-compatibility reasons. "input" is the newer
    // name and should be preferred by clients.
    pub data: Option<Bytes>,
    pub input: Option<Bytes>,

    // For non-legacy transactions
    #[serde(rename = "accessList", skip_serializing_if = "Option::is_none")]
    pub access_list: Option<AccessListArg>,
    #[serde(rename = "chainId", skip_serializing_if = "Option::is_none")]
    pub chain_id: Option<Big>,
}

impl SendTxArgs {
    pub fn is_private(&self) -> bool {
        self.private.private_for.is_some()
    }

    /// `ethapi.SendTxArgs` decoding of the members of an already opened object.
    fn read(o: &mut goargs::StructArgs) -> Result<SendTxArgs, String> {
        let mut a = SendTxArgs::default();
        a.private.read(o)?;
        if let Some(v) = o.get::<Address>("from", true)? {
            a.from = v;
        }
        a.to = o.get("to", true)?;
        a.gas = o.get("gas", true)?;
        a.gas_price = o.get("gasPrice", true)?;
        a.value = o.get("value", true)?;
        a.nonce = o.get("nonce", true)?;
        a.data = o.get("data", true)?;
        a.input = o.get("input", true)?;
        a.access_list = o.get("accessList", true)?;
        a.chain_id = o.get("chainId", true)?;
        Ok(a)
    }
}

impl RpcArg for SendTxArgs {
    fn decode(raw: &[u8]) -> Result<Self, String> {
        let Some(mut o) = goargs::open(raw, "ethapi.SendTxArgs")? else { return Ok(SendTxArgs::default()) };
        let a = SendTxArgs::read(&mut o)?;
        o.finish()?;
        Ok(a)
    }
    fn go_type() -> String {
        "ethapi.SendTxArgs".into()
    }
}

/// `AsyncSendTxArgs`
#[derive(Clone, Debug, Default, Serialize)]
pub struct AsyncSendTxArgs {
    #[serde(flatten)]
    pub args: SendTxArgs,
    #[serde(rename = "callbackUrl")]
    pub callback_url: String,
}

impl RpcArg for AsyncSendTxArgs {
    fn decode(raw: &[u8]) -> Result<Self, String> {
        let Some(mut o) = goargs::open(raw, "ethapi.AsyncSendTxArgs")? else { return Ok(AsyncSendTxArgs::default()) };
        let args = SendTxArgs::read(&mut o)?;
        let callback_url = o.get::<String>("callbackUrl", false)?.unwrap_or_default();
        o.finish()?;
        Ok(AsyncSendTxArgs { args, callback_url })
    }
    fn go_type() -> String {
        "ethapi.AsyncSendTxArgs".into()
    }
}

/// `SignTransactionResult` represents a RLP encoded signed transaction.
#[derive(Clone, Debug, Serialize)]
pub struct SignTransactionResult {
    pub raw: Bytes,
    pub tx: Transaction,
}
