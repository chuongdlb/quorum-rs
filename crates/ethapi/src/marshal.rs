//! RPC marshalling of headers, blocks, transactions and receipts (Go `internal/ethapi/api.go`:
//! `RPCMarshalHeader`, `RPCMarshalBlock`, `RPCTransaction`, `newRPCTransaction*`,
//! `getTransactionReceiptCommonCode`).
//!
//! Go builds `map[string]interface{}`, which `encoding/json` writes with sorted keys; a
//! `serde_json::Map` is a sorted map too.

use quorum_common::hexutil::{self, Big};
use quorum_common::{Address, Hash, U256};
use quorum_types::{self as types, AccessList, Block, Header, Receipt, Transaction};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub type Fields = Map<String, Value>;

pub fn to_value<T: Serialize>(v: &T) -> Value {
    serde_json::to_value(v).expect("serializable")
}

pub fn hex_u64(v: u64) -> Value {
    Value::String(hexutil::encode_u64(v))
}

pub fn hex_big(v: &U256) -> Value {
    Value::String(hexutil::encode_u256(v))
}

/// `RPCMarshalHeader` converts the given header to the RPC output.
pub fn rpc_marshal_header(head: &Header) -> Fields {
    let mut m = Fields::new();
    m.insert("number".into(), hex_big(&head.number));
    m.insert("hash".into(), to_value(&head.hash()));
    m.insert("parentHash".into(), to_value(&head.parent_hash));
    m.insert("nonce".into(), to_value(&head.nonce));
    m.insert("mixHash".into(), to_value(&head.mix_digest));
    m.insert("sha3Uncles".into(), to_value(&head.uncle_hash));
    m.insert("logsBloom".into(), to_value(&head.bloom));
    m.insert("stateRoot".into(), to_value(&head.root));
    m.insert("miner".into(), to_value(&head.coinbase));
    m.insert("difficulty".into(), hex_big(&head.difficulty));
    m.insert("extraData".into(), Value::String(hexutil::encode(&head.extra)));
    // `hexutil.Uint64(head.Size())`: Go's float -> uint64 conversion
    m.insert("size".into(), hex_u64(head.size() as u64));
    m.insert("gasLimit".into(), hex_u64(head.gas_limit));
    m.insert("gasUsed".into(), hex_u64(head.gas_used));
    m.insert("timestamp".into(), hex_u64(head.time));
    m.insert("transactionsRoot".into(), to_value(&head.tx_hash));
    m.insert("receiptsRoot".into(), to_value(&head.receipt_hash));
    m
}

/// `RPCMarshalBlock` converts the given block to the RPC output which depends on `full_tx`.
/// If `incl_tx` is true transactions are returned. When `full_tx` is true the returned block
/// contains full transaction details, otherwise it will only contain transaction hashes.
pub fn rpc_marshal_block(block: &Block, incl_tx: bool, full_tx: bool) -> Fields {
    let mut fields = rpc_marshal_header(block.header_ref());
    fields.insert("size".into(), hex_u64(block.size() as u64));

    if incl_tx {
        let txs = block.transactions();
        let transactions: Vec<Value> = txs
            .iter()
            .map(|tx| {
                if full_tx {
                    new_rpc_transaction_from_block_hash(block, &tx.hash()).map_or(Value::Null, |t| to_value(&t))
                } else {
                    to_value(&tx.hash())
                }
            })
            .collect();
        fields.insert("transactions".into(), Value::Array(transactions));
    }
    let uncle_hashes: Vec<Hash> = block.uncles().iter().map(|u| u.hash()).collect();
    fields.insert("uncles".into(), to_value(&uncle_hashes));
    fields
}

/// `RPCTransaction` represents a transaction that will serialize to the RPC representation of
/// a transaction. Field order is the Go struct order.
#[derive(Clone, Debug, Serialize)]
pub struct RpcTransaction {
    #[serde(rename = "blockHash")]
    pub block_hash: Option<Hash>,
    #[serde(rename = "blockNumber")]
    pub block_number: Option<Big>,
    pub from: Address,
    #[serde(serialize_with = "ser_u64")]
    pub gas: u64,
    #[serde(rename = "gasPrice")]
    pub gas_price: Big,
    pub hash: Hash,
    pub input: quorum_common::Bytes,
    #[serde(serialize_with = "ser_u64")]
    pub nonce: u64,
    pub to: Option<Address>,
    #[serde(rename = "transactionIndex", serialize_with = "ser_opt_u64")]
    pub transaction_index: Option<u64>,
    pub value: Big,
    #[serde(rename = "type", serialize_with = "ser_u64")]
    pub tx_type: u64,
    #[serde(rename = "accessList", skip_serializing_if = "Option::is_none")]
    pub accesses: Option<AccessList>,
    #[serde(rename = "chainId", skip_serializing_if = "Option::is_none")]
    pub chain_id: Option<Big>,
    pub v: Big,
    pub r: Big,
    pub s: Big,
}

fn ser_u64<S: serde::Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&hexutil::encode_u64(*v))
}

fn ser_opt_u64<S: serde::Serializer>(v: &Option<u64>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        Some(v) => s.serialize_str(&hexutil::encode_u64(*v)),
        None => s.serialize_none(),
    }
}

/// `newRPCTransaction` returns a transaction that will serialize to the RPC representation,
/// with the given location metadata set (if available).
pub fn new_rpc_transaction(tx: &Transaction, block_hash: Hash, block_number: u64, index: u64) -> RpcTransaction {
    // Determine the signer. For replay-protected transactions, use the most permissive
    // signer, because we assume that signers are backwards-compatible with old
    // transactions. For non-protected transactions, the homestead signer is used because the
    // return value of ChainId is zero for those transactions.
    let signer: Box<dyn types::Signer> = if tx.protected() && !tx.is_private() {
        types::latest_signer_for_chain_id(Some(tx.chain_id()))
    } else {
        Box::new(types::HomesteadSigner)
    };

    let from = types::sender(&*signer, tx).unwrap_or_default();
    let (v, r, s) = tx.raw_signature_values();
    let mut result = RpcTransaction {
        block_hash: None,
        block_number: None,
        from,
        gas: tx.gas(),
        gas_price: Big::from(tx.gas_price()),
        hash: tx.hash(),
        input: quorum_common::Bytes(tx.data().to_vec()),
        nonce: tx.nonce(),
        to: tx.to(),
        transaction_index: None,
        value: Big::from(tx.value()),
        tx_type: tx.tx_type() as u64,
        accesses: None,
        chain_id: None,
        v: Big::from(v),
        r: Big::from(r),
        s: Big::from(s),
    };
    if block_hash != Hash::default() {
        result.block_hash = Some(block_hash);
        result.block_number = Some(Big::from(U256::from(block_number)));
        result.transaction_index = Some(index);
    }
    if tx.tx_type() == types::ACCESS_LIST_TX_TYPE {
        result.accesses = Some(tx.access_list());
        result.chain_id = Some(Big::from(tx.chain_id()));
    }
    result
}

/// `newRPCPendingTransaction`
pub fn new_rpc_pending_transaction(tx: &Transaction) -> RpcTransaction {
    new_rpc_transaction(tx, Hash::default(), 0, 0)
}

/// `newRPCTransactionFromBlockIndex`
pub fn new_rpc_transaction_from_block_index(b: &Block, index: u64) -> Option<RpcTransaction> {
    let txs = b.transactions();
    if index >= txs.len() as u64 {
        return None;
    }
    Some(new_rpc_transaction(&txs[index as usize], b.hash(), b.number_u64(), index))
}

/// `newRPCRawTransactionFromBlockIndex`: the bytes of a transaction given a block and a
/// transaction index.
pub fn new_rpc_raw_transaction_from_block_index(b: &Block, index: u64) -> Option<Vec<u8>> {
    let txs = b.transactions();
    if index >= txs.len() as u64 {
        return None;
    }
    Some(txs[index as usize].marshal_binary())
}

/// `newRPCTransactionFromBlockHash` returns a transaction that will serialize to the RPC
/// representation.
pub fn new_rpc_transaction_from_block_hash(b: &Block, hash: &Hash) -> Option<RpcTransaction> {
    for (idx, tx) in b.transactions().iter().enumerate() {
        if tx.hash() == *hash {
            return new_rpc_transaction_from_block_index(b, idx as u64);
        }
    }
    None
}

/// `getTransactionReceiptCommonCode` (Quorum): common code extracted from
/// `GetTransactionReceipt()` to enable reuse.
pub fn transaction_receipt_fields(tx: &Transaction, block_hash: &Hash, block_number: u64, hash: &Hash, index: u64, receipt: &Receipt) -> Fields {
    let mut fields = Fields::new();
    fields.insert("blockHash".into(), to_value(block_hash));
    fields.insert("blockNumber".into(), hex_u64(block_number));
    fields.insert("transactionHash".into(), to_value(hash));
    fields.insert("transactionIndex".into(), hex_u64(index));
    fields.insert("from".into(), to_value(&tx.from()));
    fields.insert("to".into(), to_value(&tx.to()));
    fields.insert("gasUsed".into(), hex_u64(receipt.gas_used));
    fields.insert("cumulativeGasUsed".into(), hex_u64(receipt.cumulative_gas_used));
    fields.insert("contractAddress".into(), Value::Null);
    fields.insert("logs".into(), to_value(&receipt.logs));
    fields.insert("logsBloom".into(), to_value(&receipt.bloom));
    fields.insert("type".into(), hex_u64(tx.tx_type() as u64));
    // Quorum
    fields.insert("isPrivacyMarkerTransaction".into(), Value::Bool(tx.is_privacy_marker()));

    // Quorum
    if let Some(rr) = &receipt.revert_reason {
        if !rr.is_empty() {
            fields.insert("revertReason".into(), Value::String(hexutil::encode(rr)));
        }
    }
    // End Quorum

    // Assign receipt status or post state.
    if !receipt.post_state.is_empty() {
        fields.insert("root".into(), Value::String(hexutil::encode(&receipt.post_state)));
    } else {
        fields.insert("status".into(), hex_u64(receipt.status));
    }
    // If the ContractAddress is 20 0x0 bytes, assume it is not a contract creation
    if receipt.contract_address != Address::default() {
        fields.insert("contractAddress".into(), to_value(&receipt.contract_address));
    }
    fields
}

pub fn arc_tx_value(tx: &Arc<Transaction>) -> Value {
    json!(to_value(&**tx))
}
