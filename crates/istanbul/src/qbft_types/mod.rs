//! Port of `consensus/istanbul/qbft/types` (package `qbfttypes`): the QBFT messages and their
//! RLP encodings (`common.go`, `message.go`, `decode.go`, `commit.go`, `prepare.go`,
//! `preprepare.go`, `roundchange.go`).
//!
//! Go's `QBFTMessage` interface is the [`QbftMessage`] trait; because `Decode` hands back one of
//! four concrete types that the core then discriminates with a type switch, [`Msg`] is the sum
//! of the four (and also implements the trait).
//!
//! Differences from Go: `Sequence`/`Round` are `U256` (never nil); `PreparedRound` is an
//! `Option` (Go's nil `*big.Int`); the `log.Info("QBFT: Correctly decoded
//! SignedRoundChangePayload")` of Go's decoder is not emitted.

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use crate::Typed;
use quorum_common::{Address, Hash, U256};
use quorum_consensus::Error;
use quorum_rlp::{encode_list, Decodable, Encodable, ListDecoder};
use quorum_types::Block;

use crate::errors::*;
use crate::types::{Proposal, View};

pub const PREPREPARE_CODE: u64 = 0x12;
pub const PREPARE_CODE: u64 = 0x13;
pub const COMMIT_CODE: u64 = 0x14;
pub const ROUND_CHANGE_CODE: u64 = 0x15;

/// Go `MessageCodes`.
pub fn message_codes() -> [u64; 4] {
    [PREPREPARE_CODE, PREPARE_CODE, COMMIT_CODE, ROUND_CHANGE_CODE]
}

/// The bytes a closure appends to an empty buffer.
fn enc(f: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut v = Vec::new();
    f(&mut v);
    v
}

/// Go `Stream.Kind` size: 0 for a single byte value (`Byte` kind) and for an empty string or list.
fn next_size(buf: &[u8]) -> quorum_rlp::Result<usize> {
    let (kind, content, _) = quorum_rlp::split(buf)?;
    Ok(if kind == quorum_rlp::Kind::Byte { 0 } else { content.len() })
}

/// Go `Stream.Raw` whose result is dropped.
fn skip_value(buf: &mut &[u8]) -> quorum_rlp::Result<()> {
    let (_, _, rest) = quorum_rlp::split(buf)?;
    *buf = rest;
    Ok(())
}

/// Go `QBFTMessage`.
pub trait QbftMessage {
    fn code(&self) -> u64;
    fn view(&self) -> View;
    fn source(&self) -> Address;
    fn set_source(&mut self, address: Address);
    /// The bytes the sender signs.
    fn encode_payload_for_signing(&self) -> Vec<u8>;
    fn signature(&self) -> &[u8];
    fn set_signature(&mut self, signature: Vec<u8>);
}

/// Go `CommonPayload`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommonPayload {
    code: u64,
    source: Address,
    pub sequence: U256,
    pub round: U256,
    signature: Vec<u8>,
}

impl CommonPayload {
    fn new(code: u64, sequence: U256, round: U256) -> CommonPayload {
        CommonPayload { code, source: Address::default(), sequence, round, signature: Vec::new() }
    }

    pub fn code(&self) -> u64 {
        self.code
    }

    pub fn source(&self) -> Address {
        self.source
    }

    pub fn set_source(&mut self, address: Address) {
        self.source = address;
    }

    pub fn view(&self) -> View {
        View { sequence: self.sequence, round: self.round }
    }

    pub fn signature(&self) -> &[u8] {
        &self.signature
    }

    pub fn set_signature(&mut self, signature: Vec<u8>) {
        self.signature = signature;
    }
}

macro_rules! common_deref {
    ($t:ty, $field:ident) => {
        impl Deref for $t {
            type Target = CommonPayload;
            fn deref(&self) -> &CommonPayload {
                &self.$field
            }
        }
        impl DerefMut for $t {
            fn deref_mut(&mut self) -> &mut CommonPayload {
                &mut self.$field
            }
        }
    };
}

macro_rules! message_trait {
    ($t:ty) => {
        impl QbftMessage for $t {
            fn code(&self) -> u64 {
                self.common.code
            }
            fn view(&self) -> View {
                self.common.view()
            }
            fn source(&self) -> Address {
                self.common.source
            }
            fn set_source(&mut self, address: Address) {
                self.common.source = address;
            }
            fn encode_payload_for_signing(&self) -> Vec<u8> {
                self.payload_for_signing()
            }
            fn signature(&self) -> &[u8] {
                &self.common.signature
            }
            fn set_signature(&mut self, signature: Vec<u8>) {
                self.common.signature = signature;
            }
        }
    };
}

// ---------------------------------------------------------------------------------------------
// Prepare

/// Go `Prepare`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prepare {
    pub common: CommonPayload,
    pub digest: Hash,
}

common_deref!(Prepare, common);
message_trait!(Prepare);

impl Prepare {
    /// Go `NewPrepare`.
    pub fn new(sequence: U256, round: U256, digest: Hash) -> Prepare {
        Prepare { common: CommonPayload::new(PREPARE_CODE, sequence, round), digest }
    }

    /// Go `NewPrepareWithSigAndSource`.
    pub fn new_with_sig_and_source(sequence: U256, round: U256, digest: Hash, signature: Vec<u8>, source: Address) -> Prepare {
        let mut p = Prepare::new(sequence, round, digest);
        p.common.signature = signature;
        p.common.source = source;
        p
    }

    /// Go `EncodePayloadForSigning`: `rlp([code, [sequence, round, digest]])`.
    pub fn payload_for_signing(&self) -> Vec<u8> {
        enc(|o| {
            encode_list(o, |o| {
                self.common.code.rlp_append(o);
                encode_list(o, |o| {
                    self.common.sequence.rlp_append(o);
                    self.common.round.rlp_append(o);
                    self.digest.rlp_append(o);
                });
            })
        })
    }
}

impl fmt::Display for Prepare {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Prepare {{seq={}, round={}, digest={}}}", self.sequence, self.round, self.digest)
    }
}

impl Encodable for Prepare {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            encode_list(o, |o| {
                self.common.sequence.rlp_append(o);
                self.common.round.rlp_append(o);
                self.digest.rlp_append(o);
            });
            self.common.signature.rlp_append(o);
        });
    }
}

impl Decodable for Prepare {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf).typed("qbfttypes.Prepare")?;
        let mut p = ListDecoder::new(l.buf()).typed("qbfttypes.Prepare")?;
        let sequence: U256 = p.next().typed("qbfttypes.Prepare")?;
        let round: U256 = p.next().typed("qbfttypes.Prepare")?;
        let digest: Hash = p.next().typed("qbfttypes.Prepare")?;
        p.finish()?;
        let signature: Vec<u8> = l.next().typed("qbfttypes.Prepare")?;
        l.finish()?;
        let mut m = Prepare::new(sequence, round, digest);
        m.common.signature = signature;
        Ok(m)
    }
}

// ---------------------------------------------------------------------------------------------
// Commit

/// Go `Commit`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Commit {
    pub common: CommonPayload,
    pub digest: Hash,
    pub commit_seal: Vec<u8>,
}

common_deref!(Commit, common);
message_trait!(Commit);

impl Commit {
    /// Go `NewCommit`.
    pub fn new(sequence: U256, round: U256, digest: Hash, seal: Vec<u8>) -> Commit {
        Commit { common: CommonPayload::new(COMMIT_CODE, sequence, round), digest, commit_seal: seal }
    }

    pub fn payload_for_signing(&self) -> Vec<u8> {
        enc(|o| {
            encode_list(o, |o| {
                self.common.code.rlp_append(o);
                encode_list(o, |o| {
                    self.common.sequence.rlp_append(o);
                    self.common.round.rlp_append(o);
                    self.digest.rlp_append(o);
                    self.commit_seal.rlp_append(o);
                });
            })
        })
    }
}

impl Encodable for Commit {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            encode_list(o, |o| {
                self.common.sequence.rlp_append(o);
                self.common.round.rlp_append(o);
                self.digest.rlp_append(o);
                self.commit_seal.rlp_append(o);
            });
            self.common.signature.rlp_append(o);
        });
    }
}

impl Decodable for Commit {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf).typed("qbfttypes.Commit")?;
        let mut p = ListDecoder::new(l.buf()).typed("qbfttypes.Commit")?;
        let sequence: U256 = p.next().typed("qbfttypes.Commit")?;
        let round: U256 = p.next().typed("qbfttypes.Commit")?;
        let digest: Hash = p.next().typed("qbfttypes.Commit")?;
        let commit_seal: Vec<u8> = p.next().typed("qbfttypes.Commit")?;
        p.finish()?;
        let signature: Vec<u8> = l.next().typed("qbfttypes.Commit")?;
        l.finish()?;
        let mut m = Commit::new(sequence, round, digest, commit_seal);
        m.common.signature = signature;
        Ok(m)
    }
}

// ---------------------------------------------------------------------------------------------
// RoundChange

/// Go `SignedRoundChangePayload`: the part of a round change that is justified by prepares.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SignedRoundChangePayload {
    pub common: CommonPayload,
    pub prepared_round: Option<U256>,
    pub prepared_digest: Hash,
}

common_deref!(SignedRoundChangePayload, common);

/// Go `common.EmptyHash`.
fn empty_hash(h: &Hash) -> bool {
    *h == Hash::default()
}

impl SignedRoundChangePayload {
    /// Go `encodePayloadInternal`: `rlp([sequence, round, [] | [preparedRound, preparedDigest]])`.
    fn encode_payload_internal(&self) -> Vec<u8> {
        enc(|o| {
            encode_list(o, |o| {
                self.common.sequence.rlp_append(o);
                self.common.round.rlp_append(o);
                encode_list(o, |o| {
                    if let Some(pr) = &self.prepared_round {
                        if !empty_hash(&self.prepared_digest) {
                            pr.rlp_append(o);
                            self.prepared_digest.rlp_append(o);
                        }
                    }
                });
            })
        })
    }

    /// Go `EncodePayloadForSigning`: `rlp([code, encodedPayload])` with the payload inlined.
    pub fn payload_for_signing(&self) -> Vec<u8> {
        let payload = self.encode_payload_internal();
        enc(|o| {
            encode_list(o, |o| {
                self.common.code.rlp_append(o);
                o.extend_from_slice(&payload);
            })
        })
    }

    /// Decodes the inner `[sequence, round, prepared]` payload list into `self`.
    fn decode_payload(&mut self, buf: &mut &[u8]) -> quorum_rlp::Result<()> {
        let mut p = ListDecoder::new(buf).typed("qbfttypes.SignedRoundChangePayload")?;
        self.common.sequence = p.next().typed("qbfttypes.SignedRoundChangePayload")?;
        self.common.round = p.next().typed("qbfttypes.SignedRoundChangePayload")?;
        let mut prepared = ListDecoder::new(p.buf()).typed("qbfttypes.SignedRoundChangePayload")?;
        if !prepared.is_empty() {
            self.prepared_round = Some(prepared.next().typed("qbfttypes.SignedRoundChangePayload")?);
            self.prepared_digest = prepared.next().typed("qbfttypes.SignedRoundChangePayload")?;
        }
        prepared.finish()?;
        p.finish()?;
        Ok(())
    }
}

impl fmt::Display for SignedRoundChangePayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.prepared_round {
            Some(pr) => write!(f, "RoundChange {{seq={}, round={}, pr={}, pv={}}}", self.sequence, self.round, pr, self.prepared_digest),
            None => write!(f, "RoundChange {{seq={}, round={}, pr=<nil>, pv={}}}", self.sequence, self.round, self.prepared_digest),
        }
    }
}

impl Encodable for SignedRoundChangePayload {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        let payload = self.encode_payload_internal();
        encode_list(out, |o| {
            o.extend_from_slice(&payload);
            self.common.signature.rlp_append(o);
        });
    }
}

impl Decodable for SignedRoundChangePayload {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf).typed("qbfttypes.SignedRoundChangePayload")?;
        let mut p = SignedRoundChangePayload::default();
        p.decode_payload(l.buf())?;
        p.common.signature = l.next().typed("qbfttypes.SignedRoundChangePayload")?;
        l.finish()?;
        p.common.code = ROUND_CHANGE_CODE;
        Ok(p)
    }
}

/// Go `RoundChange`.
#[derive(Clone, Debug, Default)]
pub struct RoundChange {
    pub signed: SignedRoundChangePayload,
    pub prepared_block: Option<Arc<Block>>,
    pub justification: Vec<Prepare>,
}

impl PartialEq for RoundChange {
    /// Blocks compare by hash.
    fn eq(&self, o: &RoundChange) -> bool {
        self.signed == o.signed
            && self.justification == o.justification
            && self.prepared_block.as_ref().map(|b| b.hash()) == o.prepared_block.as_ref().map(|b| b.hash())
    }
}

impl Deref for RoundChange {
    type Target = SignedRoundChangePayload;
    fn deref(&self) -> &SignedRoundChangePayload {
        &self.signed
    }
}

impl DerefMut for RoundChange {
    fn deref_mut(&mut self) -> &mut SignedRoundChangePayload {
        &mut self.signed
    }
}

impl QbftMessage for RoundChange {
    fn code(&self) -> u64 {
        self.signed.common.code
    }
    fn view(&self) -> View {
        self.signed.common.view()
    }
    fn source(&self) -> Address {
        self.signed.common.source
    }
    fn set_source(&mut self, address: Address) {
        self.signed.common.source = address;
    }
    fn encode_payload_for_signing(&self) -> Vec<u8> {
        self.signed.payload_for_signing()
    }
    fn signature(&self) -> &[u8] {
        &self.signed.common.signature
    }
    fn set_signature(&mut self, signature: Vec<u8>) {
        self.signed.common.signature = signature;
    }
}

impl RoundChange {
    /// Go `NewRoundChange`.
    pub fn new(sequence: U256, round: U256, prepared_round: Option<U256>, prepared_block: Option<&Proposal>) -> RoundChange {
        let mut rc = RoundChange {
            signed: SignedRoundChangePayload {
                common: CommonPayload::new(ROUND_CHANGE_CODE, sequence, round),
                prepared_round,
                prepared_digest: Hash::default(),
            },
            prepared_block: None,
            justification: Vec::new(),
        };
        if let Some(b) = prepared_block {
            rc.prepared_block = Some(b.clone());
            rc.signed.prepared_digest = b.hash();
        }
        rc
    }
}

impl Encodable for RoundChange {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        let payload = self.signed.encode_payload_internal();
        encode_list(out, |o| {
            encode_list(o, |o| {
                o.extend_from_slice(&payload);
                self.signed.common.signature.rlp_append(o);
            });
            match &self.prepared_block {
                // a nil *types.Block is the empty list
                None => encode_list(o, |_| {}),
                Some(b) => b.rlp_append(o),
            }
            encode_list(o, |o| self.justification.iter().for_each(|p| p.rlp_append(o)));
        });
    }
}

impl Decodable for RoundChange {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut m = RoundChange::default();
        let mut l = ListDecoder::new(buf).typed("qbfttypes.RoundChange")?;
        {
            let mut sp = ListDecoder::new(l.buf()).typed("qbfttypes.RoundChange")?;
            m.signed.decode_payload(sp.buf())?;
            m.signed.common.signature = sp.next().typed("qbfttypes.RoundChange")?;
            sp.finish()?;
        }
        // PreparedBlock: an empty value is "no block"
        if next_size(l.buf())? == 0 {
            skip_value(l.buf())?;
        } else {
            let block: Block = l.next().typed("qbfttypes.RoundChange")?;
            if block.hash() != m.signed.prepared_digest {
                log::error!("QBFT: Error m.PreparedDigest.Hash() != digest");
                return Err(quorum_rlp::Error::decode_error(ERR_FAILED_DECODE_PREPREPARE().to_string(), "qbfttypes.RoundChange"));
            }
            m.prepared_block = Some(Arc::new(block));
        }
        // Justification
        if next_size(l.buf())? == 0 {
            skip_value(l.buf())?;
        } else {
            m.justification = l.next_vec::<Prepare>().typed("qbfttypes.RoundChange")?;
        }
        l.finish()?;
        m.signed.common.code = ROUND_CHANGE_CODE;
        Ok(m)
    }
}

// ---------------------------------------------------------------------------------------------
// Preprepare

/// Go `Preprepare`.
#[derive(Clone, Debug)]
pub struct Preprepare {
    pub common: CommonPayload,
    pub proposal: Proposal,
    pub justification_round_changes: Vec<SignedRoundChangePayload>,
    pub justification_prepares: Vec<Prepare>,
}

common_deref!(Preprepare, common);
message_trait!(Preprepare);

impl Preprepare {
    /// Go `NewPreprepare`.
    pub fn new(sequence: U256, round: U256, proposal: Proposal) -> Preprepare {
        Preprepare {
            common: CommonPayload::new(PREPREPARE_CODE, sequence, round),
            proposal,
            justification_round_changes: Vec::new(),
            justification_prepares: Vec::new(),
        }
    }

    pub fn payload_for_signing(&self) -> Vec<u8> {
        enc(|o| {
            encode_list(o, |o| {
                self.common.code.rlp_append(o);
                encode_list(o, |o| {
                    self.common.sequence.rlp_append(o);
                    self.common.round.rlp_append(o);
                    self.proposal.rlp_append(o);
                });
            })
        })
    }
}

impl fmt::Display for Preprepare {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "code: {}, sequence: {}, round: {}, proposal: {}", self.common.code, self.sequence, self.round, self.proposal.hash())
    }
}

impl Encodable for Preprepare {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            encode_list(o, |o| {
                encode_list(o, |o| {
                    self.common.sequence.rlp_append(o);
                    self.common.round.rlp_append(o);
                    self.proposal.rlp_append(o);
                });
                self.common.signature.rlp_append(o);
            });
            encode_list(o, |o| {
                encode_list(o, |o| self.justification_round_changes.iter().for_each(|r| r.rlp_append(o)));
                encode_list(o, |o| self.justification_prepares.iter().for_each(|p| p.rlp_append(o)));
            });
        });
    }
}

impl Decodable for Preprepare {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf).typed("qbfttypes.Preprepare")?;
        let (sequence, round, block, signature) = {
            let mut s = ListDecoder::new(l.buf()).typed("qbfttypes.Preprepare")?;
            let mut p = ListDecoder::new(s.buf()).typed("qbfttypes.Preprepare")?;
            let sequence: U256 = p.next().typed("qbfttypes.Preprepare")?;
            let round: U256 = p.next().typed("qbfttypes.Preprepare")?;
            let block: Block = p.next().typed("qbfttypes.Preprepare")?;
            p.finish()?;
            let signature: Vec<u8> = s.next().typed("qbfttypes.Preprepare")?;
            s.finish()?;
            (sequence, round, block, signature)
        };
        let (rcs, prepares) = {
            let mut j = ListDecoder::new(l.buf()).typed("qbfttypes.Preprepare")?;
            let rcs = j.next_vec::<SignedRoundChangePayload>().typed("qbfttypes.Preprepare")?;
            let prepares = j.next_vec::<Prepare>().typed("qbfttypes.Preprepare")?;
            j.finish()?;
            (rcs, prepares)
        };
        l.finish()?;
        let mut m = Preprepare::new(sequence, round, Arc::new(block));
        m.common.signature = signature;
        m.justification_round_changes = rcs;
        m.justification_prepares = prepares;
        Ok(m)
    }
}

// ---------------------------------------------------------------------------------------------
// Decode

/// A decoded QBFT message (Go's `QBFTMessage` interface value).
#[derive(Clone, Debug)]
pub enum Msg {
    Preprepare(Preprepare),
    Prepare(Prepare),
    Commit(Commit),
    RoundChange(RoundChange),
}

macro_rules! each {
    ($self:expr, $m:ident => $e:expr) => {
        match $self {
            Msg::Preprepare($m) => $e,
            Msg::Prepare($m) => $e,
            Msg::Commit($m) => $e,
            Msg::RoundChange($m) => $e,
        }
    };
}

impl QbftMessage for Msg {
    fn code(&self) -> u64 {
        each!(self, m => QbftMessage::code(m))
    }
    fn view(&self) -> View {
        each!(self, m => QbftMessage::view(m))
    }
    fn source(&self) -> Address {
        each!(self, m => QbftMessage::source(m))
    }
    fn set_source(&mut self, address: Address) {
        each!(self, m => QbftMessage::set_source(m, address))
    }
    fn encode_payload_for_signing(&self) -> Vec<u8> {
        each!(self, m => QbftMessage::encode_payload_for_signing(m))
    }
    fn signature(&self) -> &[u8] {
        each!(self, m => QbftMessage::signature(m))
    }
    fn set_signature(&mut self, signature: Vec<u8>) {
        each!(self, m => QbftMessage::set_signature(m, signature))
    }
}

impl Encodable for Msg {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        each!(self, m => m.rlp_append(out))
    }
}

/// Go `Decode`: decodes the payload of the message with the given code. (Go's PREPARE branch
/// reports `ErrFailedDecodeCommit`, which is reproduced.)
pub fn decode(code: u64, data: &[u8]) -> Result<Msg, Error> {
    match code {
        PREPREPARE_CODE => {
            quorum_rlp::decode::<Preprepare>(data).map(Msg::Preprepare).map_err(|_| ERR_FAILED_DECODE_PREPREPARE())
        }
        PREPARE_CODE => quorum_rlp::decode::<Prepare>(data).map(Msg::Prepare).map_err(|_| ERR_FAILED_DECODE_COMMIT()),
        COMMIT_CODE => quorum_rlp::decode::<Commit>(data).map(Msg::Commit).map_err(|_| ERR_FAILED_DECODE_COMMIT()),
        ROUND_CHANGE_CODE => {
            quorum_rlp::decode::<RoundChange>(data).map(Msg::RoundChange).map_err(|_| ERR_FAILED_DECODE_ROUND_CHANGE())
        }
        _ => Err(ERR_INVALID_MESSAGE()),
    }
}
