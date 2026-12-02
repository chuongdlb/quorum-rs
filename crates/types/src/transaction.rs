//! Port of `core/types/transaction.go`, `legacy_tx.go`, `access_list_tx.go` and the Quorum
//! transaction behaviour (private transactions, privacy marker, privacy metadata).
//!
//! Numeric fields that are `*big.Int` in Go are [`U256`] here (RLP/JSON values wider than 256
//! bits are rejected instead of being carried around; they can never be valid).

use crate::error::{Error, Result};
use crate::hashing::{prefixed_rlp_hash, rlp_hash, DerivableList};
use crate::signing::{sender, Signer};
use crate::{AccessList, PrivacyFlagType};
use quorum_common::{Address, Hash, U256};
use quorum_rlp::{encode_list, Decodable, Encodable, ListDecoder};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

/// Transaction types.
pub const LEGACY_TX_TYPE: u8 = 0;
pub const ACCESS_LIST_TX_TYPE: u8 = 1;

/// Quorum: the privacy marker precompile address (`common.QuorumPrivacyPrecompileContractAddress`).
pub fn quorum_privacy_precompile_contract_address() -> Address {
    Address::from_slice(&[0x7a])
}

/// Quorum: `MaxPrivateIntrinsicDataHex` of `common/quorum.go`.
pub const MAX_PRIVATE_INTRINSIC_DATA_HEX: &str = "11111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111";

/// LegacyTx is the transaction data of regular Ethereum transactions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LegacyTx {
    pub nonce: u64,        // nonce of sender account
    pub gas_price: U256,   // wei per gas
    pub gas: u64,          // gas limit
    pub to: Option<Address>, // nil means contract creation
    pub value: U256,       // wei amount
    pub data: Vec<u8>,     // contract invocation input data
    pub v: U256,           // signature values
    pub r: U256,
    pub s: U256,
}

/// AccessListTx is the data of EIP-2930 access list transactions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccessListTx {
    pub chain_id: U256,      // destination chain ID
    pub nonce: u64,          // nonce of sender account
    pub gas_price: U256,     // wei per gas
    pub gas: u64,            // gas limit
    pub to: Option<Address>, // nil means contract creation
    pub value: U256,         // wei amount
    pub data: Vec<u8>,       // contract invocation input data
    pub access_list: AccessList, // EIP-2930 access list
    pub v: U256,             // signature values
    pub r: U256,
    pub s: U256,
}

/// TxData is the underlying data of a transaction (Go interface implemented by `LegacyTx`
/// and `AccessListTx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TxData {
    Legacy(LegacyTx),
    AccessList(AccessListTx),
}

impl From<LegacyTx> for TxData {
    fn from(t: LegacyTx) -> Self {
        TxData::Legacy(t)
    }
}

impl From<AccessListTx> for TxData {
    fn from(t: AccessListTx) -> Self {
        TxData::AccessList(t)
    }
}

fn append_to(out: &mut Vec<u8>, to: &Option<Address>) {
    match to {
        // A nil `*common.Address` (byte array) encodes as the empty string.
        None => out.push(0x80),
        Some(a) => a.rlp_append(out),
    }
}

fn decode_to(buf: &mut &[u8]) -> quorum_rlp::Result<Option<Address>> {
    // `rlp:"nil"`: an empty string decodes to a nil pointer.
    let (content, rest) = quorum_rlp::split_string(buf)?;
    if content.is_empty() {
        *buf = rest;
        return Ok(None);
    }
    Address::rlp_decode(buf).map(Some)
}

impl Encodable for LegacyTx {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.nonce.rlp_append(o);
            self.gas_price.rlp_append(o);
            self.gas.rlp_append(o);
            append_to(o, &self.to);
            self.value.rlp_append(o);
            self.data.rlp_append(o);
            self.v.rlp_append(o);
            self.r.rlp_append(o);
            self.s.rlp_append(o);
        });
    }
}

impl Decodable for LegacyTx {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let tx = LegacyTx {
            nonce: l.next()?,
            gas_price: l.next()?,
            gas: l.next()?,
            to: decode_to(l.buf())?,
            value: l.next()?,
            data: l.next()?,
            v: l.next()?,
            r: l.next()?,
            s: l.next()?,
        };
        l.finish()?;
        Ok(tx)
    }
}

impl Encodable for AccessListTx {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.chain_id.rlp_append(o);
            self.nonce.rlp_append(o);
            self.gas_price.rlp_append(o);
            self.gas.rlp_append(o);
            append_to(o, &self.to);
            self.value.rlp_append(o);
            self.data.rlp_append(o);
            self.access_list.rlp_append(o);
            self.v.rlp_append(o);
            self.r.rlp_append(o);
            self.s.rlp_append(o);
        });
    }
}

impl Decodable for AccessListTx {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let tx = AccessListTx {
            chain_id: l.next()?,
            nonce: l.next()?,
            gas_price: l.next()?,
            gas: l.next()?,
            to: decode_to(l.buf())?,
            value: l.next()?,
            data: l.next()?,
            access_list: l.next()?,
            v: l.next()?,
            r: l.next()?,
            s: l.next()?,
        };
        l.finish()?;
        Ok(tx)
    }
}

impl Encodable for TxData {
    /// RLP encoding of the inner transaction (without the EIP-2718 type byte).
    fn rlp_append(&self, out: &mut Vec<u8>) {
        match self {
            TxData::Legacy(t) => t.rlp_append(out),
            TxData::AccessList(t) => t.rlp_append(out),
        }
    }
}

/// Go `deriveChainId`: derives the chain id from the given v parameter.
pub fn derive_chain_id(v: &U256) -> U256 {
    if v.bit_len() <= 64 {
        let v = v.as_limbs()[0];
        if v == 27 || v == 28 {
            return U256::ZERO;
        }
        // TODO(joel): this given v = 37 / 38 this constrains us to chain id 1
        return U256::from(v.wrapping_sub(35) / 2);
    }
    (*v - U256::from(35u64)) / U256::from(2u64)
}

/// Go `isProtectedV`.
pub fn is_protected_v(v: &U256) -> bool {
    if v.bit_len() <= 8 {
        let v = v.as_limbs()[0];
        return v != 27 && v != 28 && v != 1 && v != 0;
    }
    // anything not 27 or 28 is considered protected
    true
}

/// Go `sanityCheckSignature`.
pub fn sanity_check_signature(v: &U256, r: &U256, s: &U256, maybe_protected: bool) -> Result<()> {
    if is_protected_v(v) && !maybe_protected {
        return Err(Error::UnexpectedProtection);
    }
    let v64 = v.as_limbs()[0];
    let plain_v: u8 = if is_protected_v(v) {
        let chain_id = derive_chain_id(v).as_limbs()[0];
        v64.wrapping_sub(35).wrapping_sub(chain_id.wrapping_mul(2)) as u8
    } else if maybe_protected {
        // Only EIP-155 signatures can be optionally protected. Since we determined this v
        // value is not protected, it must be a raw 27 or 28.
        v64.wrapping_sub(27) as u8
    } else {
        // If the signature is not optionally protected, we assume it must already be equal
        // to the recovery id.
        v64 as u8
    };
    if !quorum_crypto::validate_signature_values(plain_v, r, s, false) {
        return Err(Error::InvalidSig);
    }
    Ok(())
}

/// Cached sender, together with the identity of the signer used to derive it.
#[derive(Clone)]
pub(crate) struct SigCache {
    pub signer: crate::signing::SignerId,
    pub from: Address,
}

/// PrivacyMetadata encapsulates privacy information to be attached to a transaction being
/// processed (Quorum).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrivacyMetadata {
    pub privacy_flag: PrivacyFlagType,
}

/// Quorum: `NewTxPrivacyMetadata`.
pub fn new_tx_privacy_metadata(privacy_flag: PrivacyFlagType) -> PrivacyMetadata {
    PrivacyMetadata { privacy_flag }
}

/// Transaction is an Ethereum transaction.
#[derive(Debug)]
pub struct Transaction {
    pub(crate) inner: TxData, // Consensus contents of a transaction
    pub(crate) time: Instant, // Time first seen locally (spam avoidance)

    // caches
    hash: OnceLock<Hash>,
    size: OnceLock<u64>,
    from: Mutex<Option<SigCache>>,

    privacy_metadata: Option<PrivacyMetadata>,
}

impl std::fmt::Debug for SigCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SigCache({:?})", self.from)
    }
}

impl Clone for Transaction {
    fn clone(&self) -> Self {
        Transaction {
            inner: self.inner.clone(),
            time: self.time,
            hash: self.hash.clone(),
            size: self.size.clone(),
            from: Mutex::new(self.from.lock().unwrap().clone()),
            privacy_metadata: self.privacy_metadata,
        }
    }
}

impl PartialEq for Transaction {
    /// Structural equality of the consensus contents (Go compares hashes in practice).
    fn eq(&self, other: &Self) -> bool {
        self.inner == other.inner
    }
}

/// Transactions implements DerivableList for transactions. Go holds `[]*Transaction`, i.e.
/// shared transactions whose caches are shared as well.
pub type Transactions = Vec<Arc<Transaction>>;

impl DerivableList for [Arc<Transaction>] {
    fn len(&self) -> usize {
        <[Arc<Transaction>]>::len(self)
    }

    /// EncodeIndex encodes the i'th transaction to w. Note that this does not check for errors
    /// because we assume that *Transaction will only ever contain valid txs that were either
    /// constructed by decoding or via public API in this package.
    fn encode_index(&self, i: usize, w: &mut Vec<u8>) {
        let tx = &self[i];
        match &tx.inner {
            TxData::Legacy(t) => t.rlp_append(w),
            TxData::AccessList(_) => tx.encode_typed(w),
        }
    }
}

impl DerivableList for Vec<Arc<Transaction>> {
    fn len(&self) -> usize {
        Vec::len(self)
    }
    fn encode_index(&self, i: usize, w: &mut Vec<u8>) {
        self.as_slice().encode_index(i, w)
    }
}

impl Transaction {
    /// NewTx creates a new transaction.
    pub fn new(inner: impl Into<TxData>) -> Transaction {
        let mut tx = Transaction::blank(inner.into());
        tx.set_decoded(0);
        tx
    }

    /// `setDecoded(inner, 0)` on a fresh transaction (used by JSON decoding).
    pub(crate) fn new_decoded(inner: TxData) -> Transaction {
        let mut tx = Transaction::blank(inner);
        tx.set_decoded(0);
        tx
    }

    fn blank(inner: TxData) -> Transaction {
        Transaction {
            inner,
            time: Instant::now(),
            hash: OnceLock::new(),
            size: OnceLock::new(),
            from: Mutex::new(None),
            privacy_metadata: None,
        }
    }

    /// setDecoded sets the size after decoding.
    fn set_decoded(&mut self, size: usize) {
        self.time = Instant::now();
        if size > 0 {
            let _ = self.size.set(size as u64);
        }
    }

    /// The consensus contents.
    pub fn inner(&self) -> &TxData {
        &self.inner
    }

    pub(crate) fn inner_mut(&mut self) -> &mut TxData {
        &mut self.inner
    }

    /// NewTransaction creates an unsigned legacy transaction.
    pub fn new_transaction(nonce: u64, to: Address, amount: U256, gas_limit: u64, gas_price: U256, data: Vec<u8>) -> Transaction {
        Transaction::new(LegacyTx {
            nonce,
            to: Some(to),
            value: amount,
            gas: gas_limit,
            gas_price,
            data,
            ..Default::default()
        })
    }

    /// NewContractCreation creates an unsigned legacy transaction.
    pub fn new_contract_creation(nonce: u64, amount: U256, gas_limit: u64, gas_price: U256, data: Vec<u8>) -> Transaction {
        Transaction::new(LegacyTx { nonce, value: amount, gas: gas_limit, gas_price, data, ..Default::default() })
    }

    /// encodeTyped writes the canonical encoding of a typed transaction to w.
    fn encode_typed(&self, w: &mut Vec<u8>) {
        w.push(self.tx_type());
        self.inner.rlp_append(w);
    }

    /// MarshalBinary returns the canonical encoding of the transaction.
    /// For legacy transactions, it returns the RLP encoding. For EIP-2718 typed transactions,
    /// it returns the type and payload.
    pub fn marshal_binary(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        match &self.inner {
            TxData::Legacy(t) => t.rlp_append(&mut buf),
            TxData::AccessList(_) => self.encode_typed(&mut buf),
        }
        buf
    }

    /// UnmarshalBinary decodes the canonical encoding of transactions.
    /// It supports legacy RLP transactions and EIP2718 typed transactions.
    pub fn unmarshal_binary(b: &[u8]) -> Result<Transaction> {
        if !b.is_empty() && b[0] > 0x7f {
            // It's a legacy transaction.
            let data: LegacyTx = quorum_rlp::decode(b)?;
            let mut tx = Transaction::blank(TxData::Legacy(data));
            tx.set_decoded(b.len());
            return Ok(tx);
        }
        // It's an EIP2718 typed transaction envelope.
        let inner = Self::decode_typed(b)?;
        let mut tx = Transaction::blank(inner);
        tx.set_decoded(b.len());
        Ok(tx)
    }

    /// decodeTyped decodes a typed transaction from the canonical format.
    fn decode_typed(b: &[u8]) -> Result<TxData> {
        if b.is_empty() {
            return Err(Error::EmptyTypedTx);
        }
        match b[0] {
            ACCESS_LIST_TX_TYPE => Ok(TxData::AccessList(quorum_rlp::decode::<AccessListTx>(&b[1..])?)),
            _ => Err(Error::TxTypeNotSupported),
        }
    }

    /// Protected says whether the transaction is replay-protected.
    pub fn protected(&self) -> bool {
        match &self.inner {
            TxData::Legacy(t) => is_protected_v(&t.v),
            _ => true,
        }
    }

    /// Type returns the transaction type.
    pub fn tx_type(&self) -> u8 {
        match &self.inner {
            TxData::Legacy(_) => LEGACY_TX_TYPE,
            TxData::AccessList(_) => ACCESS_LIST_TX_TYPE,
        }
    }

    /// ChainId returns the EIP155 chain ID of the transaction. For legacy transactions which
    /// are not replay-protected, Go derives a (meaningless) value from V.
    pub fn chain_id(&self) -> U256 {
        match &self.inner {
            TxData::Legacy(t) => derive_chain_id(&t.v),
            TxData::AccessList(t) => t.chain_id,
        }
    }

    /// Data returns the input data of the transaction.
    pub fn data(&self) -> &[u8] {
        match &self.inner {
            TxData::Legacy(t) => &t.data,
            TxData::AccessList(t) => &t.data,
        }
    }

    /// AccessList returns the access list of the transaction (empty for legacy transactions).
    pub fn access_list(&self) -> AccessList {
        match &self.inner {
            TxData::Legacy(_) => AccessList::default(),
            TxData::AccessList(t) => t.access_list.clone(),
        }
    }

    /// Borrowing variant of [`Transaction::access_list`].
    pub fn access_list_ref(&self) -> Option<&AccessList> {
        match &self.inner {
            TxData::Legacy(_) => None,
            TxData::AccessList(t) => Some(&t.access_list),
        }
    }

    /// Gas returns the gas limit of the transaction.
    pub fn gas(&self) -> u64 {
        match &self.inner {
            TxData::Legacy(t) => t.gas,
            TxData::AccessList(t) => t.gas,
        }
    }

    /// GasPrice returns the gas price of the transaction.
    pub fn gas_price(&self) -> U256 {
        match &self.inner {
            TxData::Legacy(t) => t.gas_price,
            TxData::AccessList(t) => t.gas_price,
        }
    }

    /// Value returns the ether amount of the transaction.
    pub fn value(&self) -> U256 {
        match &self.inner {
            TxData::Legacy(t) => t.value,
            TxData::AccessList(t) => t.value,
        }
    }

    /// Nonce returns the sender account nonce of the transaction.
    pub fn nonce(&self) -> u64 {
        match &self.inner {
            TxData::Legacy(t) => t.nonce,
            TxData::AccessList(t) => t.nonce,
        }
    }

    /// To returns the recipient address of the transaction. For contract-creation
    /// transactions, To returns None.
    pub fn to(&self) -> Option<Address> {
        match &self.inner {
            TxData::Legacy(t) => t.to,
            TxData::AccessList(t) => t.to,
        }
    }

    /// Cost returns gas * gasPrice + value (arbitrary precision in Go; wrapping 256-bit here,
    /// which cannot overflow for any transaction whose fields fit the consensus ranges).
    pub fn cost(&self) -> U256 {
        self.gas_price().wrapping_mul(U256::from(self.gas())).wrapping_add(self.value())
    }

    /// RawSignatureValues returns the V, R, S signature values of the transaction.
    pub fn raw_signature_values(&self) -> (U256, U256, U256) {
        match &self.inner {
            TxData::Legacy(t) => (t.v, t.r, t.s),
            TxData::AccessList(t) => (t.v, t.r, t.s),
        }
    }

    /// GasPriceCmp compares the gas prices of two transactions.
    pub fn gas_price_cmp(&self, other: &Transaction) -> std::cmp::Ordering {
        self.gas_price().cmp(&other.gas_price())
    }

    /// GasPriceIntCmp compares the gas price of the transaction against the given price.
    pub fn gas_price_int_cmp(&self, other: &U256) -> std::cmp::Ordering {
        self.gas_price().cmp(other)
    }

    /// Hash returns the transaction hash.
    pub fn hash(&self) -> Hash {
        *self.hash.get_or_init(|| match &self.inner {
            TxData::Legacy(t) => rlp_hash(t),
            TxData::AccessList(t) => prefixed_rlp_hash(ACCESS_LIST_TX_TYPE, t),
        })
    }

    /// Size returns the true RLP encoded storage size of the transaction, either by encoding
    /// and returning it, or returning a previously cached value. (As in Go the size of a typed
    /// transaction created locally excludes the type byte, while a decoded one includes it.)
    pub fn size(&self) -> u64 {
        *self.size.get_or_init(|| quorum_rlp::encode(&self.inner).len() as u64)
    }

    /// WithSignature returns a new transaction with the given signature.
    /// This signature needs to be in the [R || S || V] format where V is 0 or 1.
    pub fn with_signature(&self, signer: &dyn Signer, sig: &[u8]) -> Result<Transaction> {
        let (r, s, v) = signer.signature_values(self, sig)?;
        let mut cpy = self.inner.clone();
        match &mut cpy {
            TxData::Legacy(t) => {
                t.v = v;
                t.r = r;
                t.s = s;
            }
            TxData::AccessList(t) => {
                t.chain_id = signer.chain_id().unwrap_or(U256::ZERO);
                t.v = v;
                t.r = r;
                t.s = s;
            }
        }
        // Go builds `&Transaction{inner: cpy, time: tx.time}`: no caches, no privacy metadata.
        let mut tx = Transaction::blank(cpy);
        tx.time = self.time;
        Ok(tx)
    }

    // ---- Quorum ------------------------------------------------------------------------

    /// SetTxPrivacyMetadata (Quorum).
    pub fn set_tx_privacy_metadata(&mut self, pm: Option<PrivacyMetadata>) {
        self.privacy_metadata = pm;
    }

    /// PrivacyMetadata returns the privacy metadata of the transaction. (Quorum)
    pub fn privacy_metadata(&self) -> Option<&PrivacyMetadata> {
        self.privacy_metadata.as_ref()
    }

    /// From returns the sender address of the transaction. (Quorum)
    pub fn from(&self) -> Address {
        let signer = crate::signing::EIP2930Signer::new(Some(self.chain_id()));
        sender(&signer, self).unwrap_or_default()
    }

    /// IsPrivate: V is 37 or 38 (Quorum).
    pub fn is_private(&self) -> bool {
        // Go: `v.Uint64() == 37 || v.Uint64() == 38` (`Uint64` keeps the low 64 bits)
        let (v, _, _) = self.raw_signature_values();
        let v = v.as_limbs()[0];
        v == 37 || v == 38
    }

    /// Indicates that a transaction is private, but doesn't necessarily set the correct v
    /// value, as it can be called on an unsigned transaction.
    ///
    /// pre homestead signer, all v values were v=27 or v=28, with EIP155Signer that change,
    /// but SetPrivate() is also used on unsigned transactions to temporarily set the v value
    /// to indicate the transaction is intended to be private, and so that the correct signer
    /// can be selected. The signer will correctly set the valid v value (37 or 38): This helps
    /// minimize changes vs upstream go-ethereum code.
    ///
    /// Like in Go the cached hash/sender are *not* invalidated.
    pub fn set_private(&mut self) {
        if self.is_private() {
            return;
        }
        let v = match &mut self.inner {
            TxData::Legacy(t) => &mut t.v,
            TxData::AccessList(t) => &mut t.v,
        };
        // `v.Int64() == 28` -> 38 else 37
        *v = if v.as_limbs()[0] as i64 == 28 { U256::from(38u64) } else { U256::from(37u64) };
    }

    /// IsPrivacyMarker: the transaction is addressed to the privacy marker precompile.
    pub fn is_privacy_marker(&self) -> bool {
        self.to() == Some(quorum_privacy_precompile_contract_address())
    }

    // ---- sender cache ----------------------------------------------------------------

    pub(crate) fn cached_sender(&self, signer: &crate::signing::SignerId) -> Option<Address> {
        let g = self.from.lock().unwrap();
        match &*g {
            Some(c) if c.signer == *signer => Some(c.from),
            _ => None,
        }
    }

    pub(crate) fn store_sender(&self, signer: crate::signing::SignerId, from: Address) {
        *self.from.lock().unwrap() = Some(SigCache { signer, from });
    }

    /// AsMessage returns the transaction as a core.Message.
    pub fn as_message(&self, s: &dyn Signer) -> Result<Message> {
        let mut msg = Message {
            nonce: self.nonce(),
            gas_limit: self.gas(),
            gas_price: self.gas_price(),
            to: self.to(),
            from: Address::ZERO,
            amount: self.value(),
            data: self.data().to_vec(),
            access_list: self.access_list(),
            check_nonce: true,
            // Quorum
            is_private: self.is_private(),
            is_inner_private: false,
        };
        msg.from = sender(s, self)?;
        Ok(msg)
    }
}

impl Encodable for Transaction {
    /// EncodeRLP: legacy transactions are plain lists, typed transactions are wrapped into an
    /// RLP string (EIP-2718 envelope).
    fn rlp_append(&self, out: &mut Vec<u8>) {
        match &self.inner {
            TxData::Legacy(t) => t.rlp_append(out),
            TxData::AccessList(_) => {
                let mut buf = Vec::new();
                self.encode_typed(&mut buf);
                quorum_rlp::append_bytes(out, &buf);
            }
        }
    }
}

impl Transaction {
    /// Go `Transaction.DecodeRLP`: a list is a legacy transaction, a string an EIP-2718
    /// envelope; anything else is `rlp: expected input list`.
    pub fn decode_rlp(buf: &mut &[u8]) -> Result<Transaction> {
        let (kind, _content, _rest) = quorum_rlp::split(buf)?;
        match kind {
            quorum_rlp::Kind::List => {
                // It's a legacy transaction.
                let before = *buf;
                let inner = LegacyTx::rlp_decode(buf)?;
                let consumed = before.len() - buf.len();
                let mut tx = Transaction::blank(TxData::Legacy(inner));
                tx.set_decoded(consumed);
                Ok(tx)
            }
            quorum_rlp::Kind::String => {
                // It's an EIP-2718 typed TX envelope.
                let b = quorum_rlp::decode_bytes(buf)?;
                let inner = Transaction::decode_typed(b)?;
                let mut tx = Transaction::blank(inner);
                tx.set_decoded(b.len());
                Ok(tx)
            }
            quorum_rlp::Kind::Byte => Err(quorum_rlp::Error::ExpectedList.into()),
        }
    }
}

impl Decodable for Transaction {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        Transaction::decode_rlp(buf).map_err(|e| match e {
            Error::Rlp(e) => e,
            other => quorum_rlp::Error::Custom(other.to_string()),
        })
    }
}

// --------------------------------------------------------------------------- helpers on lists

/// TxDifference returns a new set which is the difference between a and b.
pub fn tx_difference(a: &[Arc<Transaction>], b: &[Arc<Transaction>]) -> Transactions {
    let mut keep = Vec::with_capacity(a.len());
    let remove: std::collections::HashSet<Hash> = b.iter().map(|tx| tx.hash()).collect();
    for tx in a {
        if !remove.contains(&tx.hash()) {
            keep.push(tx.clone());
        }
    }
    keep
}

/// TxByNonce: sorts a list of transactions by their nonces (stable like Go's `sort.Sort` is
/// not, but nonces from one account are unique).
pub fn sort_tx_by_nonce(txs: &mut [Arc<Transaction>]) {
    txs.sort_by_key(|tx| tx.nonce());
}

/// TxByPriceAndTime `Less(i, j)`: higher price first; equal prices use the time first seen.
pub fn tx_by_price_and_time_less(a: &Transaction, b: &Transaction) -> bool {
    // If the prices are equal, use the time the transaction was first seen for
    // deterministic sorting
    match a.gas_price().cmp(&b.gas_price()) {
        std::cmp::Ordering::Equal => a.time < b.time,
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
    }
}

/// Port of `container/heap` over a `TxByPriceAndTime` slice.
mod heap {
    use super::*;

    fn less(h: &[Arc<Transaction>], i: usize, j: usize) -> bool {
        tx_by_price_and_time_less(&h[i], &h[j])
    }

    fn up(h: &mut [Arc<Transaction>], mut j: usize) {
        loop {
            if j == 0 {
                break;
            }
            let i = (j - 1) / 2; // parent
            if i == j || !less(h, j, i) {
                break;
            }
            h.swap(i, j);
            j = i;
        }
    }

    fn down(h: &mut [Arc<Transaction>], i0: usize, n: usize) -> bool {
        let mut i = i0;
        loop {
            let j1 = 2 * i + 1;
            if j1 >= n {
                break;
            }
            let mut j = j1; // left child
            let j2 = j1 + 1;
            if j2 < n && less(h, j2, j1) {
                j = j2; // = 2*i + 2  // right child
            }
            if !less(h, j, i) {
                break;
            }
            h.swap(i, j);
            i = j;
        }
        i > i0
    }

    pub fn init(h: &mut [Arc<Transaction>]) {
        let n = h.len();
        if n < 2 {
            return;
        }
        let mut i = n / 2;
        while i > 0 {
            i -= 1;
            down(h, i, n);
        }
    }

    pub fn fix(h: &mut [Arc<Transaction>], i: usize) {
        let n = h.len();
        if !down(h, i, n) {
            up(h, i);
        }
    }

    pub fn pop(h: &mut Vec<Arc<Transaction>>) -> Option<Arc<Transaction>> {
        let n = h.len();
        if n == 0 {
            return None;
        }
        let n = n - 1;
        h.swap(0, n);
        down(h, 0, n);
        h.pop()
    }
}

/// TransactionsByPriceAndNonce represents a set of transactions that can return transactions
/// in a profit-maximizing sorted order, while supporting removing entire batches of
/// transactions for non-executable accounts.
pub struct TransactionsByPriceAndNonce {
    txs: HashMap<Address, Transactions>, // Per account nonce-sorted list of transactions
    heads: Transactions,                 // Next transaction for each unique account (price heap)
    signer: Box<dyn Signer>,             // Signer for the set of transactions
}

impl TransactionsByPriceAndNonce {
    /// NewTransactionsByPriceAndNonce creates a transaction set that can retrieve price sorted
    /// transactions in a nonce-honouring way.
    ///
    /// Note, the input map is reowned so the caller should not interact any more with it
    /// after providing it to the constructor.
    pub fn new(signer: Box<dyn Signer>, mut txs: HashMap<Address, Transactions>) -> Self {
        // Initialize a price and received time based heap with the head transactions
        let mut heads: Transactions = Vec::with_capacity(txs.len());
        let froms: Vec<Address> = txs.keys().copied().collect();
        for from in froms {
            let acc_txs = txs.get(&from).unwrap();
            // Ensure the sender address is from the signer
            let acc = sender(signer.as_ref(), &acc_txs[0]).unwrap_or_default();
            if acc != from {
                txs.remove(&from);
                continue;
            }
            heads.push(acc_txs[0].clone());
            let rest = acc_txs[1..].to_vec();
            txs.insert(from, rest);
        }
        heap::init(&mut heads);

        // Assemble and return the transaction set
        TransactionsByPriceAndNonce { txs, heads, signer }
    }

    /// Peek returns the next transaction by price.
    pub fn peek(&self) -> Option<&Arc<Transaction>> {
        self.heads.first()
    }

    /// Shift replaces the current best head with the next one from the same account.
    pub fn shift(&mut self) {
        let acc = sender(self.signer.as_ref(), &self.heads[0]).unwrap_or_default();
        if let Some(txs) = self.txs.get_mut(&acc) {
            if !txs.is_empty() {
                let next = txs.remove(0);
                self.heads[0] = next;
                heap::fix(&mut self.heads, 0);
                return;
            }
        }
        heap::pop(&mut self.heads);
    }

    /// Pop removes the best transaction, *not* replacing it with the next one from the same
    /// account. This should be used when a transaction cannot be executed and hence all
    /// subsequent ones should be discarded from the same account.
    pub fn pop(&mut self) {
        heap::pop(&mut self.heads);
    }
}

/// Message is a fully derived transaction and implements core.Message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Message {
    to: Option<Address>,
    from: Address,
    nonce: u64,
    amount: U256,
    gas_limit: u64,
    gas_price: U256,
    data: Vec<u8>,
    access_list: AccessList,
    check_nonce: bool,
    // Quorum
    is_private: bool,
    is_inner_private: bool,
}

impl Message {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        from: Address,
        to: Option<Address>,
        nonce: u64,
        amount: U256,
        gas_limit: u64,
        gas_price: U256,
        data: Vec<u8>,
        access_list: AccessList,
        check_nonce: bool,
    ) -> Message {
        Message { from, to, nonce, amount, gas_limit, gas_price, data, access_list, check_nonce, ..Default::default() }
    }

    pub fn from(&self) -> Address {
        self.from
    }
    pub fn to(&self) -> Option<Address> {
        self.to
    }
    pub fn gas_price(&self) -> U256 {
        self.gas_price
    }
    pub fn value(&self) -> U256 {
        self.amount
    }
    pub fn gas(&self) -> u64 {
        self.gas_limit
    }
    pub fn nonce(&self) -> u64 {
        self.nonce
    }
    pub fn data(&self) -> &[u8] {
        &self.data
    }
    pub fn access_list(&self) -> &AccessList {
        &self.access_list
    }
    pub fn check_nonce(&self) -> bool {
        self.check_nonce
    }

    /// Quorum
    pub fn is_private(&self) -> bool {
        self.is_private
    }

    /// Quorum
    pub fn is_inner_private(&self) -> bool {
        self.is_inner_private
    }

    /// Quorum
    pub fn with_inner_private_flag(mut self, is_inner_private_txn: bool) -> Message {
        self.is_inner_private = is_inner_private_txn;
        self
    }

    /// overriding msg.data so that when tesseera.receive is invoked we get nothing back
    pub fn with_empty_private_data(mut self, b: bool) -> Message {
        if b {
            self.data = vec![0u8; 64]; // common.EncryptedPayloadHash{}.Bytes()
        }
        self
    }
}

impl std::fmt::Display for Transaction {
    /// Quorum's `Transaction.String`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (v, r, s) = self.raw_signature_values();
        let from = {
            let signer = crate::signing::EIP2930Signer::new(Some(self.chain_id()));
            match sender(&signer, self) {
                Err(_) => "[invalid sender: invalid sig]".to_string(),
                Ok(a) => hex::encode(a.0),
            }
        };
        let to = match self.to() {
            None => "[contract creation]".to_string(),
            Some(a) => hex::encode(a.0),
        };
        let enc = quorum_rlp::encode(&self.inner);
        write!(
            f,
            "\n\tTX({})\n\tContract: {}\n\tFrom:     {}\n\tTo:       {}\n\tNonce:    {}\n\tGasPrice: {:#x}\n\tGasLimit  {:#x}\n\tValue:    {:#x}\n\tData:     0x{}\n\tV:        {:#x}\n\tR:        {:#x}\n\tS:        {:#x}\n\tHex:      {}\n",
            hex::encode(self.hash().0),
            self.to().is_none(),
            from,
            to,
            self.nonce(),
            self.cost(),
            self.gas(),
            self.value(),
            hex::encode(self.data()),
            v,
            r,
            s,
            hex::encode(enc),
        )
    }
}
