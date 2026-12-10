//! Port of `core/types/transaction_signing.go` and `transaction_signing_private.go`.

use crate::error::{Error, Result};
use crate::hashing::hash_bytes;
use crate::transaction::{Transaction, TxData, ACCESS_LIST_TX_TYPE, LEGACY_TX_TYPE};
use quorum_common::{keccak256, Address, Hash, U256};
use quorum_crypto::PrivateKey;
use quorum_params::ChainConfig;
use quorum_rlp::{encode_list, Encodable};

/// The identity of a signer for the purposes of `Signer.Equal` (and the sender cache).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignerId {
    Frontier,
    Homestead,
    EIP155(U256),
    EIP2930(U256),
    QuorumPrivate,
}

/// Signer encapsulates transaction signature handling. The name of this type is slightly
/// misleading because Signers don't actually sign, they're just for validating and processing
/// of signatures.
pub trait Signer: Send + Sync {
    /// Sender returns the sender address of the transaction.
    fn sender(&self, tx: &Transaction) -> Result<Address>;

    /// SignatureValues returns the raw R, S, V values corresponding to the given signature.
    fn signature_values(&self, tx: &Transaction, sig: &[u8]) -> Result<(U256, U256, U256)>;

    /// ChainID (None for the Frontier/Homestead/Quorum private signers).
    fn chain_id(&self) -> Option<U256>;

    /// Hash returns 'signature hash', i.e. the transaction hash that is signed by the private
    /// key. This hash does not uniquely identify the transaction.
    fn hash(&self, tx: &Transaction) -> Hash;

    /// Identity used by `Equal`.
    fn id(&self) -> SignerId;

    /// Equal returns true if the given signer is the same as the receiver.
    fn equal(&self, other: &dyn Signer) -> bool {
        self.id() == other.id()
    }
}

/// Sender returns the address derived from the signature (V, R, S) using secp256k1 elliptic
/// curve and an error if it failed deriving or upon an incorrect signature.
///
/// Sender may cache the address, allowing it to be used regardless of signing method. The
/// cache is invalidated if the cached signer does not match the signer used in the current
/// call.
pub fn sender(signer: &dyn Signer, tx: &Transaction) -> Result<Address> {
    let id = signer.id();
    if let Some(from) = tx.cached_sender(&id) {
        return Ok(from);
    }
    let addr = signer.sender(tx)?;
    tx.store_sender(id, addr);
    Ok(addr)
}

/// MakeSigner returns a Signer based on the given chain config and block number.
pub fn make_signer(config: &ChainConfig, block_number: &U256) -> Box<dyn Signer> {
    if config.is_berlin(block_number) {
        Box::new(EIP2930Signer::new(config.chain_id))
    } else if config.is_eip155(block_number) {
        Box::new(EIP155Signer::new(config.chain_id))
    } else if config.is_homestead(block_number) {
        Box::new(HomesteadSigner)
    } else {
        Box::new(FrontierSigner)
    }
}

/// LatestSigner returns the 'most permissive' Signer available for the given chain
/// configuration. Specifically, this enables support of EIP-155 replay protection and
/// EIP-2930 access list transactions when their respective forks are scheduled to occur at
/// any block number in the chain config.
pub fn latest_signer(config: &ChainConfig) -> Box<dyn Signer> {
    if config.chain_id.is_some() {
        if config.berlin_block.is_some() || config.yolo_v3_block.is_some() {
            return Box::new(EIP2930Signer::new(config.chain_id));
        }
        if config.eip155_block.is_some() {
            return Box::new(EIP155Signer::new(config.chain_id));
        }
    }
    Box::new(HomesteadSigner)
}

/// LatestSignerForChainID returns the 'most permissive' Signer available. Specifically, this
/// enables support for EIP-155 replay protection and all implemented EIP-2718 transaction
/// types if chainID is non-nil.
pub fn latest_signer_for_chain_id(chain_id: Option<U256>) -> Box<dyn Signer> {
    match chain_id {
        None => Box::new(HomesteadSigner),
        Some(_) => Box::new(EIP2930Signer::new(chain_id)),
    }
}

/// SignTx signs the transaction using the given signer and private key.
pub fn sign_tx(tx: &Transaction, s: &dyn Signer, prv: &PrivateKey) -> Result<Transaction> {
    let h = s.hash(tx);
    let sig = quorum_crypto::sign(&h.0, prv)?;
    tx.with_signature(s, &sig)
}

/// SignNewTx creates a transaction and signs it.
pub fn sign_new_tx(prv: &PrivateKey, s: &dyn Signer, txdata: impl Into<TxData>) -> Result<Transaction> {
    let tx = Transaction::new(txdata);
    sign_tx(&tx, s, prv)
}

/// MustSignNewTx creates a transaction and signs it. This panics if the transaction cannot
/// be signed.
pub fn must_sign_new_tx(prv: &PrivateKey, s: &dyn Signer, txdata: impl Into<TxData>) -> Transaction {
    sign_new_tx(prv, s, txdata).expect("failed to sign transaction")
}

// ------------------------------------------------------------------------------------------

fn chain_id_mul(chain_id: &U256) -> U256 {
    chain_id.wrapping_mul(U256::from(2u64))
}

fn rlp_to(o: &mut Vec<u8>, to: Option<Address>) {
    match to {
        None => o.push(0x80),
        Some(a) => a.rlp_append(o),
    }
}

/// `rlpHash([]interface{}{nonce, gasPrice, gas, to, value, data})`
fn frontier_hash(tx: &Transaction) -> Hash {
    let mut b = Vec::with_capacity(128);
    encode_list(&mut b, |o| {
        tx.nonce().rlp_append(o);
        tx.gas_price().rlp_append(o);
        tx.gas().rlp_append(o);
        rlp_to(o, tx.to());
        tx.value().rlp_append(o);
        tx.data().rlp_append(o);
    });
    hash_bytes(&b)
}

/// `rlpHash([]interface{}{nonce, gasPrice, gas, to, value, data, chainId, uint(0), uint(0)})`
fn eip155_hash(tx: &Transaction, chain_id: &U256) -> Hash {
    let mut b = Vec::with_capacity(128);
    encode_list(&mut b, |o| {
        tx.nonce().rlp_append(o);
        tx.gas_price().rlp_append(o);
        tx.gas().rlp_append(o);
        rlp_to(o, tx.to());
        tx.value().rlp_append(o);
        tx.data().rlp_append(o);
        chain_id.rlp_append(o);
        0u64.rlp_append(o);
        0u64.rlp_append(o);
    });
    hash_bytes(&b)
}

/// Go `decodeSignature`: panics if `sig` is not 65 bytes long.
fn decode_signature(sig: &[u8]) -> (U256, U256, U256) {
    if sig.len() != quorum_crypto::SIGNATURE_LENGTH {
        panic!("wrong size for signature: got {}, want {}", sig.len(), quorum_crypto::SIGNATURE_LENGTH);
    }
    let r = U256::from_be_slice(&sig[..32]);
    let s = U256::from_be_slice(&sig[32..64]);
    let v = U256::from(sig[64].wrapping_add(27));
    (r, s, v)
}

/// Quorum: `isPrivate(v)`: v is 37 or 38 marks the transaction as private.
///
/// Note: this means quorum chains cannot have a public ethereum chainId == 1, as the EIP155 v
/// param is `37` and `38` for the public Ethereum chain.
pub fn is_private_v(v: &U256) -> bool {
    *v == U256::from(37u64) || *v == U256::from(38u64)
}

/// Go `recoverPlain`.
fn recover_plain(sighash: &Hash, r: &U256, s: &U256, vb: &U256, homestead: bool) -> Result<Address> {
    if vb.bit_len() > 8 {
        return Err(Error::InvalidSig);
    }
    // private transaction has a v value of 37 or 38
    let offset: u64 = if is_private_v(vb) { 37 } else { 27 };
    let v = vb.as_limbs()[0].wrapping_sub(offset) as u8;
    if !quorum_crypto::validate_signature_values(v, r, s, homestead) {
        return Err(Error::InvalidSig);
    }
    // encode the signature in uncompressed format
    let mut sig = [0u8; quorum_crypto::SIGNATURE_LENGTH];
    sig[..32].copy_from_slice(&r.to_be_bytes::<32>());
    sig[32..64].copy_from_slice(&s.to_be_bytes::<32>());
    sig[64] = v;
    // recover the public key from the signature
    let pubkey = quorum_crypto::ecrecover(&sighash.0, &sig)?;
    if pubkey.is_empty() || pubkey[0] != 4 {
        return Err(Error::InvalidPublicKey);
    }
    let h = keccak256(&pubkey[1..]);
    Ok(Address::from_slice(&h.0[12..]))
}

// ------------------------------------------------------------------------------- Frontier

/// FrontierSigner implements Signer using the frontier rules.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrontierSigner;

impl Signer for FrontierSigner {
    fn sender(&self, tx: &Transaction) -> Result<Address> {
        if tx.tx_type() != LEGACY_TX_TYPE {
            return Err(Error::TxTypeNotSupported);
        }
        let (v, r, s) = tx.raw_signature_values();
        recover_plain(&self.hash(tx), &r, &s, &v, false)
    }

    /// SignatureValues returns signature values. This signature needs to be in the
    /// [R || S || V] format where V is 0 or 1.
    fn signature_values(&self, tx: &Transaction, sig: &[u8]) -> Result<(U256, U256, U256)> {
        if tx.tx_type() != LEGACY_TX_TYPE {
            return Err(Error::TxTypeNotSupported);
        }
        let (r, s, v) = decode_signature(sig);
        Ok((r, s, v))
    }

    fn chain_id(&self) -> Option<U256> {
        None
    }

    fn hash(&self, tx: &Transaction) -> Hash {
        frontier_hash(tx)
    }

    fn id(&self) -> SignerId {
        SignerId::Frontier
    }
}

// ------------------------------------------------------------------------------ Homestead

/// HomesteadSigner implements Signer using the homestead rules.
#[derive(Clone, Copy, Debug, Default)]
pub struct HomesteadSigner;

impl Signer for HomesteadSigner {
    fn sender(&self, tx: &Transaction) -> Result<Address> {
        if tx.tx_type() != LEGACY_TX_TYPE {
            return Err(Error::TxTypeNotSupported);
        }
        let (v, r, s) = tx.raw_signature_values();
        recover_plain(&self.hash(tx), &r, &s, &v, true)
    }

    fn signature_values(&self, tx: &Transaction, sig: &[u8]) -> Result<(U256, U256, U256)> {
        FrontierSigner.signature_values(tx, sig)
    }

    fn chain_id(&self) -> Option<U256> {
        None
    }

    fn hash(&self, tx: &Transaction) -> Hash {
        frontier_hash(tx)
    }

    fn id(&self) -> SignerId {
        SignerId::Homestead
    }
}

// --------------------------------------------------------------------------------- EIP155

/// EIP155Signer implements Signer using the EIP-155 rules. This accepts transactions which
/// are replay-protected as well as unprotected homestead transactions.
#[derive(Clone, Copy, Debug)]
pub struct EIP155Signer {
    chain_id: U256,
    chain_id_mul: U256,
}

impl EIP155Signer {
    /// NewEIP155Signer (a nil chain id is treated as zero).
    pub fn new(chain_id: Option<U256>) -> EIP155Signer {
        let chain_id = chain_id.unwrap_or(U256::ZERO);
        EIP155Signer { chain_id, chain_id_mul: chain_id_mul(&chain_id) }
    }
}

impl Signer for EIP155Signer {
    fn sender(&self, tx: &Transaction) -> Result<Address> {
        if tx.is_private() {
            return QuorumPrivateTxSigner.sender(tx);
        }
        if tx.tx_type() != LEGACY_TX_TYPE {
            return Err(Error::TxTypeNotSupported);
        }
        if !tx.protected() {
            return HomesteadSigner.sender(tx);
        }
        if tx.chain_id() != self.chain_id {
            return Err(Error::InvalidChainId);
        }
        let (v, r, s) = tx.raw_signature_values();
        let v = v.wrapping_sub(self.chain_id_mul).wrapping_sub(U256::from(8u64));
        recover_plain(&self.hash(tx), &r, &s, &v, true)
    }

    /// SignatureValues returns signature values. This signature needs to be in the
    /// [R || S || V] format where V is 0 or 1.
    fn signature_values(&self, tx: &Transaction, sig: &[u8]) -> Result<(U256, U256, U256)> {
        if tx.tx_type() != LEGACY_TX_TYPE {
            return Err(Error::TxTypeNotSupported);
        }
        let (r, s, mut v) = decode_signature(sig);
        if !self.chain_id.is_zero() {
            v = U256::from(sig[64].wrapping_add(35) as u64);
            v = v.wrapping_add(self.chain_id_mul);
        }
        Ok((r, s, v))
    }

    fn chain_id(&self) -> Option<U256> {
        Some(self.chain_id)
    }

    fn hash(&self, tx: &Transaction) -> Hash {
        eip155_hash(tx, &self.chain_id)
    }

    fn id(&self) -> SignerId {
        SignerId::EIP155(self.chain_id)
    }
}

// -------------------------------------------------------------------------------- EIP2930

/// EIP2930Signer accepts EIP-2930 access list transactions, EIP-155 replay protected
/// transactions, and legacy Homestead transactions.
#[derive(Clone, Copy, Debug)]
pub struct EIP2930Signer {
    base: EIP155Signer,
}

impl EIP2930Signer {
    /// NewEIP2930Signer.
    pub fn new(chain_id: Option<U256>) -> EIP2930Signer {
        EIP2930Signer { base: EIP155Signer::new(chain_id) }
    }
}

impl Signer for EIP2930Signer {
    fn sender(&self, tx: &Transaction) -> Result<Address> {
        // Quorum
        if tx.is_private() {
            return QuorumPrivateTxSigner.sender(tx);
        }
        // End Quorum
        let (v, r, s) = tx.raw_signature_values();
        let v = match tx.tx_type() {
            LEGACY_TX_TYPE => {
                if !tx.protected() {
                    return HomesteadSigner.sender(tx);
                }
                v.wrapping_sub(self.base.chain_id_mul).wrapping_sub(U256::from(8u64))
            }
            // ACL txs are defined to use 0 and 1 as their recovery id, add 27 to become
            // equivalent to unprotected Homestead signatures.
            ACCESS_LIST_TX_TYPE => v.wrapping_add(U256::from(27u64)),
            _ => return Err(Error::TxTypeNotSupported),
        };
        if tx.chain_id() != self.base.chain_id {
            return Err(Error::InvalidChainId);
        }
        recover_plain(&self.hash(tx), &r, &s, &v, true)
    }

    fn signature_values(&self, tx: &Transaction, sig: &[u8]) -> Result<(U256, U256, U256)> {
        match tx.inner() {
            TxData::Legacy(_) => self.base.signature_values(tx, sig),
            TxData::AccessList(txdata) => {
                // Check that chain ID of tx matches the signer. We also accept ID zero here,
                // because it indicates that the chain ID was not specified in the tx.
                if !txdata.chain_id.is_zero() && txdata.chain_id != self.base.chain_id {
                    return Err(Error::InvalidChainId);
                }
                let (r, s, _) = decode_signature(sig);
                let v = U256::from(sig[64] as u64);
                Ok((r, s, v))
            }
        }
    }

    fn chain_id(&self) -> Option<U256> {
        Some(self.base.chain_id)
    }

    /// Hash returns the hash to be signed by the sender. It does not uniquely identify the
    /// transaction.
    fn hash(&self, tx: &Transaction) -> Hash {
        match tx.tx_type() {
            LEGACY_TX_TYPE => eip155_hash(tx, &self.base.chain_id),
            ACCESS_LIST_TX_TYPE => {
                let mut b = Vec::with_capacity(128);
                b.push(ACCESS_LIST_TX_TYPE);
                encode_list(&mut b, |o| {
                    self.base.chain_id.rlp_append(o);
                    tx.nonce().rlp_append(o);
                    tx.gas_price().rlp_append(o);
                    tx.gas().rlp_append(o);
                    rlp_to(o, tx.to());
                    tx.value().rlp_append(o);
                    tx.data().rlp_append(o);
                    match tx.access_list_ref() {
                        Some(al) => al.rlp_append(o),
                        None => append_bytes_list_empty(o),
                    }
                });
                hash_bytes(&b)
            }
            // This _should_ not happen, but in case someone sends in a bad json struct via
            // RPC, it's probably more prudent to return an empty hash instead of killing
            // the node with a panic
            _ => Hash::ZERO,
        }
    }

    fn id(&self) -> SignerId {
        SignerId::EIP2930(self.base.chain_id)
    }
}

fn append_bytes_list_empty(o: &mut Vec<u8>) {
    o.push(0xc0);
}

// --------------------------------------------------------------------------------- Quorum

/// Quorum: signs with Homestead, obtains sender from the Homestead recovery; V is 37 or 38.
#[derive(Clone, Copy, Debug, Default)]
pub struct QuorumPrivateTxSigner;

impl Signer for QuorumPrivateTxSigner {
    fn sender(&self, tx: &Transaction) -> Result<Address> {
        HomesteadSigner.sender(tx)
    }

    /// SignatureValues returns signature values. This signature needs to be in the
    /// [R || S || V] format where V is 0 or 1.
    fn signature_values(&self, tx: &Transaction, sig: &[u8]) -> Result<(U256, U256, U256)> {
        let (r, s, _) = HomesteadSigner.signature_values(tx, sig)?;
        // update v for private transaction marker: needs to be 37 (0+37) or 38 (1+37) for a
        // private transaction.
        let v = U256::from(sig[64].wrapping_add(37) as u64);
        Ok((r, s, v))
    }

    fn chain_id(&self) -> Option<U256> {
        None
    }

    fn hash(&self, tx: &Transaction) -> Hash {
        HomesteadSigner.hash(tx)
    }

    fn id(&self) -> SignerId {
        SignerId::QuorumPrivate
    }
}
