//! Port of `core/types/receipt.go` and `gen_receipt_json.go` (including the Quorum private
//! state / privacy marker receipt extensions and the legacy storage formats).

use crate::bloom9::Bloom;
use crate::error::{Error, Result};
use crate::hashing::DerivableList;
use crate::jsonutil::*;
use crate::log::{Log, LogForStorage};
use crate::mps::PrivateStateIdentifier;
use crate::signing::{make_signer, sender};
use crate::transaction::{Transaction, ACCESS_LIST_TX_TYPE, LEGACY_TX_TYPE};
use quorum_common::{hexutil, Address, Hash, U256};
use quorum_params::ChainConfig;
use quorum_rlp::{append_bytes, encode_list, Decodable, Encodable, ListDecoder};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

/// ReceiptStatusFailed is the status code of a transaction if execution failed.
pub const RECEIPT_STATUS_FAILED: u64 = 0;

/// ReceiptStatusSuccessful is the status code of a transaction if execution succeeded.
pub const RECEIPT_STATUS_SUCCESSFUL: u64 = 1;

const RECEIPT_STATUS_FAILED_RLP: &[u8] = &[];
const RECEIPT_STATUS_SUCCESSFUL_RLP: &[u8] = &[0x01];

/// Receipt represents the results of a transaction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Receipt {
    // Quorum: the embedded `QuorumReceiptExtraData`.
    /// PSReceipts supports the execution of a private transaction on multiple private states
    /// in which receipts are produced per PSI. It is also used by privacy marker
    /// transactions, where PSReceipts contains only the receipt for the internal private
    /// transaction. (Go map iteration order is random, ours is sorted by PSI.)
    pub ps_receipts: Option<BTreeMap<PrivateStateIdentifier, Receipt>>,
    /// support saving the revert reason into the receipt itself for later consultation.
    pub revert_reason: Option<Vec<u8>>,

    // Consensus fields: These fields are defined by the Yellow Paper
    pub tx_type: u8,
    pub post_state: Vec<u8>,
    pub status: u64,
    pub cumulative_gas_used: u64,
    pub bloom: Bloom,
    pub logs: Vec<Log>,

    // Implementation fields: These fields are added by geth when processing a transaction.
    // They are stored in the chain database.
    pub tx_hash: Hash,
    pub contract_address: Address,
    pub gas_used: u64,

    // Inclusion information: These fields provide information about the inclusion of the
    // transaction corresponding to this receipt.
    pub block_hash: Hash,
    pub block_number: Option<U256>,
    /// Go `uint`
    pub transaction_index: u64,
}

/// QuorumReceiptExtraData contains additional fields to be stored for receipts introduced by
/// Quorum.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuorumReceiptExtraData {
    pub ps_receipts: Option<BTreeMap<PrivateStateIdentifier, Receipt>>,
    pub revert_reason: Option<Vec<u8>>,
}

/// Receipts implements DerivableList for receipts.
pub type Receipts = Vec<Receipt>;

fn invalid_status(b: &[u8]) -> quorum_rlp::Error {
    quorum_rlp::Error::Custom(format!("invalid receipt status {}", hex::encode(b)))
}

/// CreateBloom creates a bloom filter out of the give Receipts (+Logs).
pub fn create_bloom(receipts: &[Receipt]) -> Bloom {
    let mut bin = Bloom::default();
    for r in receipts {
        bin.add_logs(&r.logs);
    }
    bin
}

impl Receipt {
    /// NewReceipt creates a barebone transaction receipt, copying the init fields.
    /// Deprecated: create receipts using a struct literal instead.
    pub fn new(root: &[u8], failed: bool, cumulative_gas_used: u64) -> Receipt {
        Receipt {
            tx_type: LEGACY_TX_TYPE,
            post_state: root.to_vec(),
            cumulative_gas_used,
            status: if failed { RECEIPT_STATUS_FAILED } else { RECEIPT_STATUS_SUCCESSFUL },
            ..Default::default()
        }
    }

    fn status_encoding(&self) -> &[u8] {
        if self.post_state.is_empty() {
            if self.status == RECEIPT_STATUS_FAILED {
                return RECEIPT_STATUS_FAILED_RLP;
            }
            return RECEIPT_STATUS_SUCCESSFUL_RLP;
        }
        &self.post_state
    }

    /// Go `setStatus`.
    fn set_status(&mut self, post_state_or_status: &[u8]) -> quorum_rlp::Result<()> {
        if post_state_or_status == RECEIPT_STATUS_SUCCESSFUL_RLP {
            self.status = RECEIPT_STATUS_SUCCESSFUL;
        } else if post_state_or_status == RECEIPT_STATUS_FAILED_RLP {
            self.status = RECEIPT_STATUS_FAILED;
        } else if post_state_or_status.len() == 32 {
            self.post_state = post_state_or_status.to_vec();
        } else {
            return Err(invalid_status(post_state_or_status));
        }
        Ok(())
    }

    /// The `receiptRLP` list `[PostStateOrStatus, CumulativeGasUsed, Bloom, Logs]`.
    fn append_consensus_rlp(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.status_encoding().rlp_append(o);
            self.cumulative_gas_used.rlp_append(o);
            self.bloom.rlp_append(o);
            encode_list(o, |o| {
                for l in &self.logs {
                    l.rlp_append(o);
                }
            });
        });
    }

    /// Go `Receipt.EncodeRLP`: flattens the consensus fields of a receipt into an RLP
    /// stream. If no post state is present, byzantium fork is assumed. Fails with
    /// `ErrTxTypeNotSupported` for unknown receipt types.
    pub fn encode_rlp(&self, out: &mut Vec<u8>) -> Result<()> {
        if self.tx_type == LEGACY_TX_TYPE {
            self.append_consensus_rlp(out);
            return Ok(());
        }
        // It's an EIP-2718 typed TX receipt.
        if self.tx_type != ACCESS_LIST_TX_TYPE {
            return Err(Error::TxTypeNotSupported);
        }
        let mut buf = Vec::with_capacity(64);
        buf.push(self.tx_type);
        self.append_consensus_rlp(&mut buf);
        append_bytes(out, &buf);
        Ok(())
    }

    /// Go `setFromRLP`.
    fn set_from_rlp(&mut self, data: ReceiptRlp) -> quorum_rlp::Result<()> {
        self.cumulative_gas_used = data.cumulative_gas_used;
        self.bloom = data.bloom;
        self.logs = data.logs;
        self.set_status(&data.post_state_or_status)
    }

    /// Go `Receipt.DecodeRLP` into a fresh receipt.
    pub fn decode_rlp(buf: &mut &[u8]) -> quorum_rlp::Result<Receipt> {
        let (kind, _, _) = quorum_rlp::split(buf)?;
        let mut r = Receipt::default();
        match kind {
            quorum_rlp::Kind::List => {
                // It's a legacy receipt.
                let dec = ReceiptRlp::rlp_decode(buf)?;
                r.tx_type = LEGACY_TX_TYPE;
                r.set_from_rlp(dec)?;
                Ok(r)
            }
            quorum_rlp::Kind::String => {
                // It's an EIP-2718 typed tx receipt.
                let b = quorum_rlp::decode_bytes(buf)?;
                if b.is_empty() {
                    return Err(quorum_rlp::Error::Custom("empty typed receipt bytes".into()));
                }
                r.tx_type = b[0];
                if r.tx_type == ACCESS_LIST_TX_TYPE {
                    let dec: ReceiptRlp = quorum_rlp::decode(&b[1..])?;
                    r.set_from_rlp(dec)?;
                    return Ok(r);
                }
                Err(quorum_rlp::Error::Custom(Error::TxTypeNotSupported.to_string()))
            }
            quorum_rlp::Kind::Byte => Err(quorum_rlp::Error::ExpectedList),
        }
    }

    /// Size returns the approximate memory used by all internal contents. It is used to
    /// approximate and limit the memory consumption of various caches. (`unsafe.Sizeof` is
    /// taken from the Go 64-bit layout: Receipt 472 bytes, Log 184 bytes.)
    pub fn size(&self) -> f64 {
        const SIZEOF_RECEIPT: usize = 472;
        const SIZEOF_LOG: usize = 184;
        let mut size = SIZEOF_RECEIPT + self.post_state.len();
        size += self.logs.len() * SIZEOF_LOG;
        for log in &self.logs {
            size += log.topics.len() * 32 + log.data.len();
        }
        size as f64
    }

    /// Quorum: `FillReceiptExtraDataFromStorage`.
    pub fn fill_receipt_extra_data_from_storage(&mut self, data: Option<&QuorumReceiptExtraData>) {
        let Some(data) = data else { return };
        if let Some(ps) = &data.ps_receipts {
            self.ps_receipts = Some(ps.clone());
        }
        if let Some(rr) = &data.revert_reason {
            self.revert_reason = Some(rr.clone());
        }
    }

    // ------------------------------------------------------------------- storage encoding

    /// Go `ReceiptForStorage.EncodeRLP`: flattens all content fields of a receipt into an
    /// RLP stream.
    pub fn encode_for_storage(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.status_encoding().rlp_append(o);
            self.cumulative_gas_used.rlp_append(o);
            append_logs_for_storage(o, &self.logs);
        });
    }

    /// Go `ReceiptForStorage.DecodeRLP`: loads both consensus and implementation fields of a
    /// receipt from an RLP stream (trying the newest format first).
    pub fn decode_for_storage(buf: &mut &[u8]) -> quorum_rlp::Result<Receipt> {
        // Retrieve the entire receipt blob as we need to try multiple decoders
        let blob = quorum_rlp::RawValue::rlp_decode(buf)?.0;
        if let Ok(r) = decode_stored_receipt_rlp(&blob) {
            return Ok(r);
        }
        // reverse order for MPS receipts as it is the less likely encoding
        if let Ok(r) = decode_stored_mps_receipt_rlp(&blob) {
            return Ok(r);
        }
        if let Ok(r) = decode_v3_stored_receipt_rlp(&blob) {
            return Ok(r);
        }
        decode_v4_stored_receipt_rlp(&blob)
    }

    /// Go `ReceiptForStorageMPSV1.EncodeRLP`: the original encoding for ReceiptForStorage at
    /// the time of the MPS release.
    pub fn encode_for_storage_mps_v1(&self, out: &mut Vec<u8>) {
        let Some(ps) = &self.ps_receipts else {
            self.encode_for_storage(out);
            return;
        };
        encode_list(out, |o| {
            self.status_encoding().rlp_append(o);
            self.cumulative_gas_used.rlp_append(o);
            append_logs_for_storage(o, &self.logs);
            encode_list(o, |o| {
                for (key, val) in ps {
                    encode_list(o, |o| {
                        key.0.as_bytes().rlp_append_str(o);
                        val.encode_for_storage(o);
                    });
                }
            });
        });
    }
}

trait AppendStr {
    fn rlp_append_str(&self, out: &mut Vec<u8>);
}
impl AppendStr for [u8] {
    fn rlp_append_str(&self, out: &mut Vec<u8>) {
        append_bytes(out, self)
    }
}

fn append_logs_for_storage(o: &mut Vec<u8>, logs: &[Log]) {
    encode_list(o, |o| {
        for l in logs {
            // LogForStorage encodes the consensus fields only.
            l.rlp_append(o);
        }
    });
}

fn decode_logs_for_storage(buf: &mut &[u8]) -> quorum_rlp::Result<Vec<Log>> {
    Ok(quorum_rlp::decode_vec::<LogForStorage>(buf)?.into_iter().map(|l| l.0).collect())
}

// The consensus encoding of a receipt (`receiptRLP`).
struct ReceiptRlp {
    post_state_or_status: Vec<u8>,
    cumulative_gas_used: u64,
    bloom: Bloom,
    logs: Vec<Log>,
}

impl Decodable for ReceiptRlp {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let r = ReceiptRlp {
            post_state_or_status: l.next()?,
            cumulative_gas_used: l.next()?,
            bloom: l.next()?,
            logs: quorum_rlp::decode_vec(l.buf())?,
        };
        l.finish()?;
        Ok(r)
    }
}

impl Encodable for Receipt {
    /// Go `Receipt.EncodeRLP`. The infallible trait cannot report `ErrTxTypeNotSupported`:
    /// use [`Receipt::encode_rlp`] for receipts of unknown type (this panics for them).
    fn rlp_append(&self, out: &mut Vec<u8>) {
        self.encode_rlp(out).expect("receipt type not supported")
    }
}

impl Decodable for Receipt {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        Receipt::decode_rlp(buf)
    }
}

/// ReceiptForStorage is a wrapper around a Receipt that flattens and parses the entire
/// content of a receipt, as opposed to only the consensus fields originally.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReceiptForStorage(pub Receipt);

impl Encodable for ReceiptForStorage {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        self.0.encode_for_storage(out)
    }
}

impl Decodable for ReceiptForStorage {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        Receipt::decode_for_storage(buf).map(ReceiptForStorage)
    }
}

/// ReceiptForStorageMPSV1: the original encoding for ReceiptForStorage at the time of the
/// MPS release (encode only in Go).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReceiptForStorageMPSV1(pub Receipt);

impl Encodable for ReceiptForStorageMPSV1 {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        self.0.encode_for_storage_mps_v1(out)
    }
}

// `storedReceiptRLP`: [PostStateOrStatus, CumulativeGasUsed, Logs]
fn decode_stored_receipt_rlp(blob: &[u8]) -> quorum_rlp::Result<Receipt> {
    let mut b = blob;
    let mut l = ListDecoder::new(&mut b)?;
    let status: Vec<u8> = l.next()?;
    let cum: u64 = l.next()?;
    let logs = decode_logs_for_storage(l.buf())?;
    l.finish()?;
    check_done(b)?;
    let mut r = Receipt::default();
    r.set_status(&status)?;
    r.cumulative_gas_used = cum;
    r.logs = logs;
    r.bloom = create_bloom(std::slice::from_ref(&r));
    Ok(r)
}

fn check_done(rest: &[u8]) -> quorum_rlp::Result<()> {
    if rest.is_empty() {
        Ok(())
    } else {
        Err(quorum_rlp::Error::MoreThanOneValue)
    }
}

// `v4StoredReceiptRLP`: [PostStateOrStatus, CumulativeGasUsed, TxHash, ContractAddress, Logs, GasUsed]
fn decode_v4_stored_receipt_rlp(blob: &[u8]) -> quorum_rlp::Result<Receipt> {
    let mut b = blob;
    let mut l = ListDecoder::new(&mut b)?;
    let status: Vec<u8> = l.next()?;
    let cum: u64 = l.next()?;
    let tx_hash: Hash = l.next()?;
    let contract_address: Address = l.next()?;
    let logs = decode_logs_for_storage(l.buf())?;
    let gas_used: u64 = l.next()?;
    l.finish()?;
    check_done(b)?;
    let mut r = Receipt::default();
    r.set_status(&status)?;
    r.cumulative_gas_used = cum;
    r.tx_hash = tx_hash;
    r.contract_address = contract_address;
    r.gas_used = gas_used;
    r.logs = logs;
    r.bloom = create_bloom(std::slice::from_ref(&r));
    Ok(r)
}

// `v3StoredReceiptRLP`: [PostStateOrStatus, CumulativeGasUsed, Bloom, TxHash, ContractAddress, Logs, GasUsed]
fn decode_v3_stored_receipt_rlp(blob: &[u8]) -> quorum_rlp::Result<Receipt> {
    let mut b = blob;
    let mut l = ListDecoder::new(&mut b)?;
    let status: Vec<u8> = l.next()?;
    let cum: u64 = l.next()?;
    let bloom: Bloom = l.next()?;
    let tx_hash: Hash = l.next()?;
    let contract_address: Address = l.next()?;
    let logs = decode_logs_for_storage(l.buf())?;
    let gas_used: u64 = l.next()?;
    l.finish()?;
    check_done(b)?;
    let mut r = Receipt::default();
    r.set_status(&status)?;
    r.cumulative_gas_used = cum;
    r.bloom = bloom;
    r.tx_hash = tx_hash;
    r.contract_address = contract_address;
    r.gas_used = gas_used;
    r.logs = logs;
    Ok(r)
}

/// Decodes a PSI (a Go `string`) the way `rlp` decodes a string kind: any byte string, which
/// must be valid... Go does not validate UTF-8 for `string`; we go through lossy conversion
/// only for non UTF-8 input.
fn decode_psi(buf: &mut &[u8]) -> quorum_rlp::Result<PrivateStateIdentifier> {
    let b = quorum_rlp::decode_bytes(buf)?;
    Ok(PrivateStateIdentifier(String::from_utf8_lossy(b).into_owned()))
}

// `storedMPSReceiptRLP`: [PostStateOrStatus, CumulativeGasUsed, Logs, PSReceipts [[Key, storedReceiptRLP]]]
fn decode_stored_mps_receipt_rlp(blob: &[u8]) -> quorum_rlp::Result<Receipt> {
    let mut b = blob;
    let mut l = ListDecoder::new(&mut b)?;
    let status: Vec<u8> = l.next()?;
    let cum: u64 = l.next()?;
    let logs = decode_logs_for_storage(l.buf())?;
    // PSReceipts
    let mut entries: Vec<(PrivateStateIdentifier, Vec<u8>, u64, Vec<Log>)> = Vec::new();
    {
        let mut pl = ListDecoder::new(l.buf())?;
        while !pl.is_empty() {
            let mut e = ListDecoder::new(pl.buf())?;
            let key = decode_psi(e.buf())?;
            // Value: storedReceiptRLP
            let mut v = ListDecoder::new(e.buf())?;
            let vs: Vec<u8> = v.next()?;
            let vc: u64 = v.next()?;
            let vl = decode_logs_for_storage(v.buf())?;
            v.finish()?;
            e.finish()?;
            entries.push((key, vs, vc, vl));
        }
        pl.finish()?;
    }
    l.finish()?;
    check_done(b)?;

    let mut r = Receipt::default();
    r.set_status(&status)?;
    r.cumulative_gas_used = cum;
    r.logs = logs;
    r.bloom = create_bloom(std::slice::from_ref(&r));

    if !entries.is_empty() {
        let mut map = BTreeMap::new();
        for (key, vs, vc, mut vl) in entries {
            let mut rec = Receipt::default();
            rec.set_status(&vs)?;
            rec.cumulative_gas_used = vc;
            for lg in vl.iter_mut() {
                lg.psi = key.clone();
            }
            rec.logs = vl;
            rec.bloom = create_bloom(std::slice::from_ref(&rec));
            map.insert(key, rec);
        }
        r.ps_receipts = Some(map);
    }
    Ok(r)
}

// -------------------------------------------------------------------- extra data (Quorum)

impl QuorumReceiptExtraData {
    /// Go `IsEmpty`.
    pub fn is_empty(&self) -> bool {
        self.ps_receipts.as_ref().map_or(true, |m| m.is_empty()) && self.revert_reason.is_none()
    }

    /// Go `QuorumReceiptExtraData.DecodeRLP`.
    pub fn decode_rlp(buf: &mut &[u8]) -> quorum_rlp::Result<QuorumReceiptExtraData> {
        let blob = quorum_rlp::RawValue::rlp_decode(buf)?.0;
        let (kind, content, _) = quorum_rlp::split(&blob)?;
        if kind != quorum_rlp::Kind::List {
            return Err(quorum_rlp::Error::Custom(format!(
                "unexpected content type (expecting list) {}",
                match kind {
                    quorum_rlp::Kind::Byte => 0,
                    quorum_rlp::Kind::String => 1,
                    quorum_rlp::Kind::List => 2,
                }
            )));
        }
        let mut r = QuorumReceiptExtraData::default();
        if content.is_empty() {
            return Ok(r);
        }
        // Go `rlp.SplitUint64(content)`: the first element must be a canonical uint64.
        let (_, _, rest) = quorum_rlp::split(content)?;
        let version: u64 = quorum_rlp::decode(&content[..content.len() - rest.len()])?;
        match version {
            1 => {
                decode_stored_quorum_receipt_extra_data_v1(&mut r, &blob)?;
                Ok(r)
            }
            v => Err(quorum_rlp::Error::Custom(format!("unknown version {v}"))),
        }
    }

    /// Go `QuorumReceiptExtraData.EncodeRLP`.
    pub fn encode_rlp(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            1u64.rlp_append(o); // Version
            encode_list(o, |o| {
                if let Some(ps) = &self.ps_receipts {
                    for (key, val) in ps {
                        encode_list(o, |o| {
                            append_bytes(o, key.0.as_bytes());
                            // storedReceiptExtraDataV1
                            encode_list(o, |o| {
                                val.status_encoding().rlp_append(o);
                                val.cumulative_gas_used.rlp_append(o);
                                append_logs_for_storage(o, &val.logs);
                                // nil and empty RevertReason both encode as the empty string
                                val.revert_reason.as_deref().unwrap_or(&[]).rlp_append(o);
                                val.tx_hash.rlp_append(o);
                                val.contract_address.rlp_append(o);
                            });
                        });
                    }
                }
            });
            self.revert_reason.as_deref().unwrap_or(&[]).rlp_append(o);
        });
    }
}

impl Encodable for QuorumReceiptExtraData {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        self.encode_rlp(out)
    }
}

impl Decodable for QuorumReceiptExtraData {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        QuorumReceiptExtraData::decode_rlp(buf)
    }
}

/// `storedQuorumReceiptExtraDataV1RLP`: [Version, PSReceipts [[Key, storedReceiptExtraDataV1]], RevertReason]
fn decode_stored_quorum_receipt_extra_data_v1(r: &mut QuorumReceiptExtraData, blob: &[u8]) -> quorum_rlp::Result<()> {
    let mut b = blob;
    let mut l = ListDecoder::new(&mut b)?;
    let _version: u64 = l.next()?;
    let mut entries = Vec::new();
    {
        let mut pl = ListDecoder::new(l.buf())?;
        while !pl.is_empty() {
            let mut e = ListDecoder::new(pl.buf())?;
            let key = decode_psi(e.buf())?;
            let mut v = ListDecoder::new(e.buf())?;
            let status: Vec<u8> = v.next()?;
            let cum: u64 = v.next()?;
            let logs = decode_logs_for_storage(v.buf())?;
            let revert: Vec<u8> = v.next()?;
            let tx_hash: Hash = v.next()?;
            let contract_address: Address = v.next()?;
            v.finish()?;
            e.finish()?;
            entries.push((key, status, cum, logs, revert, tx_hash, contract_address));
        }
        pl.finish()?;
    }
    let revert_reason: Vec<u8> = l.next()?;
    l.finish()?;
    check_done(b)?;

    // convertPrivateReceiptsForDecoding
    let mut ps = None;
    if !entries.is_empty() {
        let mut map = BTreeMap::new();
        for (key, status, cum, mut logs, revert, tx_hash, contract_address) in entries {
            let mut rec = Receipt::default();
            rec.set_status(&status)?;
            rec.cumulative_gas_used = cum;
            for lg in logs.iter_mut() {
                lg.psi = key.clone();
            }
            rec.logs = logs;
            rec.bloom = create_bloom(std::slice::from_ref(&rec));
            rec.revert_reason = Some(revert);
            rec.tx_hash = tx_hash;
            rec.contract_address = contract_address;
            map.insert(key, rec);
        }
        ps = Some(map);
    }
    r.ps_receipts = ps;
    r.revert_reason = Some(revert_reason);
    Ok(())
}

// --------------------------------------------------------------------------- DerivableList

impl DerivableList for [Receipt] {
    fn len(&self) -> usize {
        <[Receipt]>::len(self)
    }

    /// EncodeIndex encodes the i'th receipt to w. For unsupported types nothing is written.
    /// Since this is for DeriveSha, the error will be caught matching the derived hash to
    /// the block.
    fn encode_index(&self, i: usize, w: &mut Vec<u8>) {
        let r = &self[i];
        match r.tx_type {
            LEGACY_TX_TYPE => r.append_consensus_rlp(w),
            ACCESS_LIST_TX_TYPE => {
                w.push(ACCESS_LIST_TX_TYPE);
                r.append_consensus_rlp(w);
            }
            _ => {}
        }
    }
}

impl DerivableList for Vec<Receipt> {
    fn len(&self) -> usize {
        Vec::len(self)
    }
    fn encode_index(&self, i: usize, w: &mut Vec<u8>) {
        self.as_slice().encode_index(i, w)
    }
}

/// Flatten takes a list of private receipts, which will be the "private" PSI receipt, and
/// flatten all the MPS receipts into a single list, which the bloom can work with.
pub fn flatten(receipts: &[Receipt]) -> Vec<&Receipt> {
    let mut out = Vec::new();
    for r in receipts {
        out.push(r);
        if let Some(ps) = &r.ps_receipts {
            for p in ps.values() {
                out.push(p);
            }
        }
    }
    out
}

/// Quorum: CopyReceipts makes a deep copy of the given receipts.
pub fn copy_receipts(receipts: &[Receipt]) -> Vec<Receipt> {
    receipts.to_vec()
}

/// DeriveFields fills the receipts with their computed fields based on consensus data and
/// contextual infos like containing block and transactions.
///
/// Quorum: provides additional support for Multiple Private State and Privacy Marker
/// Transactions, where the private receipts are held under the relevant `ps_receipts`.
///
/// Go shares `*Receipt` pointers between the per-PSI lists; this port reproduces that with
/// an arena of receipts and index lists (see `derive_fields_orig`). Lists are processed in
/// PSI order (Go: random map order).
pub fn derive_fields(
    r: &mut [Receipt],
    config: &ChainConfig,
    hash: Hash,
    number: u64,
    txs: &[Arc<Transaction>],
) -> Result<()> {
    let n = r.len();
    // Work on a copy of Receipts so we don't modify the original receipts until the end
    let mut arena: Vec<Receipt> = r.iter().map(|x| Receipt { ps_receipts: None, ..x.clone() }).collect();
    // Per receipt: the private receipts (moved into the arena) in PSI order.
    let mut ps_idx: Vec<Option<Vec<(PrivateStateIdentifier, usize)>>> = Vec::with_capacity(n);
    for x in r.iter() {
        match &x.ps_receipts {
            None => ps_idx.push(None),
            Some(m) => {
                let mut v = Vec::with_capacity(m.len());
                for (psi, rec) in m {
                    arena.push(Receipt { ps_receipts: None, ..rec.clone() });
                    v.push((psi.clone(), arena.len() - 1));
                }
                ps_idx.push(Some(v));
            }
        }
    }

    // flatten all the MPS receipts, so that we have a flat array for deriveFieldsOrig()
    let mut all_receipts: BTreeMap<PrivateStateIdentifier, Vec<Option<usize>>> = BTreeMap::new();
    let mut all_public: Vec<usize> = Vec::new();
    let empty_psi = PrivateStateIdentifier::empty_psi();
    for i in 0..n {
        let Some(tx) = txs.get(i) else {
            return Err(Error::Msg("transaction and receipt count mismatch".into()));
        };

        // if receipt is public, append to all known PSIs
        if !tx.is_private() {
            for list in all_receipts.values_mut() {
                list.push(Some(i));
            }
        }

        // if this is a private tx or a privacy marker tx then receipt.PSReceipts must be
        // processed to add the PSI version of the receipt to all the relevant PSI arrays
        let mut empty_receipt = None;
        if let Some(ps) = &ps_idx[i] {
            for (psi, idx) in ps {
                // if this PSI doesn't yet exist in allReceipts then add it
                let list = all_receipts.entry(psi.clone()).or_insert_with(|| all_public.iter().map(|&j| Some(j)).collect());
                list.push(Some(*idx));
                if *psi == empty_psi {
                    empty_receipt = Some(*idx);
                }
            }
        }
        // add the empty PSI receipt to all the currently tracked PSIs
        for list in all_receipts.values_mut() {
            if list.len() < i + 1 {
                list.push(empty_receipt);
            }
        }

        all_public.push(i);
    }

    // now we have all the receipts, so derive all their fields
    for list in all_receipts.values() {
        derive_fields_orig(&mut arena, list, config, hash, number, txs)?;
    }
    let public_list: Vec<Option<usize>> = all_public.iter().map(|&j| Some(j)).collect();
    derive_fields_orig(&mut arena, &public_list, config, hash, number, txs)?;

    // fields now derived, put back into correct order
    let mut tmp: Vec<Receipt> = Vec::with_capacity(n);
    for i in 0..n {
        let mut rec = arena[all_public[i]].clone();
        rec.ps_receipts = None;
        if let Some(ps) = &ps_idx[i] {
            let mut map = BTreeMap::new();
            for (psi, _) in ps {
                let Some(k) = all_receipts[psi][i] else {
                    return Err(Error::Msg("invalid memory address or nil pointer dereference".into()));
                };
                // check original receipt, to see if TxnHash was populated, if so then it
                // was a PMT receipt
                if let Some(orig) = r[i].ps_receipts.as_ref().and_then(|m| m.get(psi)) {
                    if orig.tx_hash != Hash::ZERO {
                        // PMT private receipts - TxnHash & ContractAddress were decoded
                        // from store, so preserve those
                        arena[k].tx_hash = orig.tx_hash;
                        arena[k].contract_address = orig.contract_address;
                    }
                }
                map.insert(psi.clone(), arena[k].clone());
            }
            rec.ps_receipts = Some(map);
        }
        tmp.push(rec);
    }
    for (i, t) in tmp.into_iter().enumerate() {
        r[i] = t;
    }
    Ok(())
}

/// Go `deriveFieldsOrig`: the original DeriveFields from upstream, over a list of arena
/// indices (`None` is a nil receipt pointer, which panics in Go).
fn derive_fields_orig(
    arena: &mut [Receipt],
    list: &[Option<usize>],
    config: &ChainConfig,
    hash: Hash,
    number: u64,
    txs: &[Arc<Transaction>],
) -> Result<()> {
    let signer = make_signer(config, &U256::from(number));

    let mut log_index = 0u64;
    if txs.len() != list.len() {
        return Err(Error::Msg("transaction and receipt count mismatch".into()));
    }
    for i in 0..list.len() {
        let Some(k) = list[i] else {
            return Err(Error::Msg("invalid memory address or nil pointer dereference".into()));
        };
        let tx = &txs[i];
        let prev_cum = if i > 0 {
            match list[i - 1] {
                Some(p) => arena[p].cumulative_gas_used,
                None => return Err(Error::Msg("invalid memory address or nil pointer dereference".into())),
            }
        } else {
            0
        };
        let rc = &mut arena[k];
        // The transaction type and hash can be retrieved from the transaction itself
        rc.tx_type = tx.tx_type();
        rc.tx_hash = tx.hash();

        // block location fields
        rc.block_hash = hash;
        rc.block_number = Some(U256::from(number));
        rc.transaction_index = i as u64;

        // The contract address can be derived from the transaction itself
        if tx.to().is_none() {
            // Deriving the signer is expensive, only do if it's actually needed
            let from = sender(signer.as_ref(), tx).unwrap_or_default();
            rc.contract_address = quorum_crypto::create_address(from, tx.nonce());
        }
        // The used gas can be calculated based on previous r
        if i == 0 {
            rc.gas_used = rc.cumulative_gas_used;
        } else {
            rc.gas_used = rc.cumulative_gas_used.wrapping_sub(prev_cum);
        }
        // The derived log fields can simply be set from the block and transaction
        let tx_hash = rc.tx_hash;
        for lg in rc.logs.iter_mut() {
            lg.block_number = number;
            lg.block_hash = hash;
            lg.tx_hash = tx_hash;
            lg.tx_index = i as u64;
            lg.index = log_index;
            log_index += 1;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------------------------ JSON

impl Serialize for Receipt {
    /// Go `Receipt.MarshalJSON` (gen_receipt_json.go). `type` is `omitempty` (omitted when
    /// 0), `blockNumber` is omitted when nil; `blockHash` (an array) is always present.
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(None)?;
        if self.tx_type != 0 {
            m.serialize_entry("type", &hexutil::encode_u64(self.tx_type as u64))?;
        }
        m.serialize_entry("root", &hexutil::encode(&self.post_state))?;
        m.serialize_entry("status", &hexutil::encode_u64(self.status))?;
        m.serialize_entry("cumulativeGasUsed", &hexutil::encode_u64(self.cumulative_gas_used))?;
        m.serialize_entry("logsBloom", &self.bloom)?;
        m.serialize_entry("logs", &self.logs)?;
        m.serialize_entry("transactionHash", &self.tx_hash)?;
        m.serialize_entry("contractAddress", &self.contract_address)?;
        m.serialize_entry("gasUsed", &hexutil::encode_u64(self.gas_used))?;
        m.serialize_entry("blockHash", &self.block_hash)?;
        if let Some(bn) = &self.block_number {
            m.serialize_entry("blockNumber", &hexutil::encode_u256(bn))?;
        }
        m.serialize_entry("transactionIndex", &hexutil::encode_u64(self.transaction_index))?;
        m.end()
    }
}

impl Receipt {
    /// Go `Receipt.UnmarshalJSON`. Fields absent from the input keep the values of `self`
    /// (as in Go, which decodes into the existing receipt).
    pub fn apply_json(&mut self, v: &Value) -> std::result::Result<(), String> {
        let o = Obj::new(v, "Receipt")?;
        let ty = o.hex_u64("type", "hexutil.Uint64")?;
        let post_state = o.hex_bytes("root")?;
        let status = o.hex_u64("status", "hexutil.Uint64")?;
        let cum = o.hex_u64("cumulativeGasUsed", "hexutil.Uint64")?;
        let bloom = match o.get("logsBloom") {
            None => None,
            Some(Value::String(s)) => Some(Bloom::from_text(s)?),
            Some(v) => return Err(type_error(kind(v), "Receipt", "logsBloom", "types.Bloom")),
        };
        let logs = match o.array("logs", "[]*types.Log")? {
            None => None,
            Some(a) => {
                let mut out = Vec::with_capacity(a.len());
                for e in a {
                    out.push(Log::from_value(e)?);
                }
                Some(out)
            }
        };
        let tx_hash = o.hash("transactionHash")?;
        let contract_address = o.address("contractAddress")?;
        let gas_used = o.hex_u64("gasUsed", "hexutil.Uint64")?;
        let block_hash = o.hash("blockHash")?;
        let block_number = o.hex_big("blockNumber")?;
        let tx_index = o.hex_u64("transactionIndex", "hexutil.Uint")?;

        if let Some(t) = ty {
            self.tx_type = t as u8;
        }
        if let Some(p) = post_state {
            self.post_state = p;
        }
        if let Some(s) = status {
            self.status = s;
        }
        self.cumulative_gas_used = cum.ok_or_else(|| "missing required field 'cumulativeGasUsed' for Receipt".to_string())?;
        self.bloom = bloom.ok_or_else(|| "missing required field 'logsBloom' for Receipt".to_string())?;
        self.logs = logs.ok_or_else(|| "missing required field 'logs' for Receipt".to_string())?;
        self.tx_hash = tx_hash.ok_or_else(|| "missing required field 'transactionHash' for Receipt".to_string())?;
        if let Some(a) = contract_address {
            self.contract_address = a;
        }
        self.gas_used = gas_used.ok_or_else(|| "missing required field 'gasUsed' for Receipt".to_string())?;
        if let Some(h) = block_hash {
            self.block_hash = h;
        }
        if let Some(b) = block_number {
            self.block_number = Some(b);
        }
        if let Some(i) = tx_index {
            self.transaction_index = i;
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for Receipt {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        let mut r = Receipt::default();
        r.apply_json(&v).map_err(serde::de::Error::custom)?;
        Ok(r)
    }
}
