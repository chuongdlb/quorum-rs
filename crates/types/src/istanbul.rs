//! Port of `core/types/istanbul.go`.

use crate::error::Error;
use crate::header::{copy_header, Header};
use quorum_common::{Address, Hash};
use quorum_rlp::{encode_list, Decodable, Encodable, ListDecoder};

/// IstanbulDigest represents a hash of "Istanbul practical byzantine fault tolerance" to
/// identify whether the block is from Istanbul consensus engine.
pub const ISTANBUL_DIGEST: Hash = Hash([
    0x63, 0x74, 0x69, 0x63, 0x61, 0x6c, 0x20, 0x62, 0x79, 0x7a, 0x61, 0x6e, 0x74, 0x69, 0x6e, 0x65, 0x20, 0x66, 0x61, 0x75, 0x6c, 0x74, 0x20,
    0x74, 0x6f, 0x6c, 0x65, 0x72, 0x61, 0x6e, 0x63, 0x65,
]);

/// Fixed number of extra-data bytes reserved for validator vanity.
pub const ISTANBUL_EXTRA_VANITY: usize = 32;
/// Fixed number of extra-data bytes reserved for validator seal.
pub const ISTANBUL_EXTRA_SEAL: usize = 65;

/// Magic number to vote on adding a new validator.
pub const QBFT_AUTH_VOTE: u8 = 0xFF;
/// Magic number to vote on removing a validator.
pub const QBFT_DROP_VOTE: u8 = 0x00;

/// IstanbulExtra represents the legacy IBFT header extradata.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IstanbulExtra {
    pub validators: Vec<Address>,
    pub seal: Vec<u8>,
    pub committed_seal: Vec<Vec<u8>>,
}

impl Encodable for IstanbulExtra {
    /// EncodeRLP serializes ist into the Ethereum RLP format.
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            encode_list(o, |o| self.validators.iter().for_each(|v| v.rlp_append(o)));
            self.seal.rlp_append(o);
            encode_list(o, |o| self.committed_seal.iter().for_each(|s| s.rlp_append(o)));
        });
    }
}

impl Decodable for IstanbulExtra {
    /// DecodeRLP implements rlp.Decoder, and load the istanbul fields from a RLP stream.
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let validators = quorum_rlp::decode_vec::<Address>(l.buf())?;
        let seal: Vec<u8> = l.next()?;
        let committed_seal = quorum_rlp::decode_vec::<Vec<u8>>(l.buf())?;
        l.finish()?;
        Ok(IstanbulExtra { validators, seal, committed_seal })
    }
}

/// ExtractIstanbulExtra extracts all values of the IstanbulExtra from the header. It returns
/// an error if the length of the given extra-data is less than 32 bytes or the extra-data
/// can not be decoded.
pub fn extract_istanbul_extra(h: &Header) -> Result<IstanbulExtra, Error> {
    if h.extra.len() < ISTANBUL_EXTRA_VANITY {
        return Err(Error::InvalidIstanbulHeaderExtra);
    }
    Ok(quorum_rlp::decode::<IstanbulExtra>(&h.extra[ISTANBUL_EXTRA_VANITY..])?)
}

/// FilteredHeader returns a filtered header which some information (like seal, committed
/// seals) are clean to fulfill the Istanbul hash rules. It first check if the extradata can
/// be extracted into IstanbulExtra if that fails, it extracts extradata into QBFTExtra
/// struct.
pub fn filtered_header(h: &Header) -> Option<Header> {
    // Check if the header extradata can be decoded in IstanbulExtra, if yes, then call
    // IstanbulFilteredHeader() if not then call QBFTFilteredHeader()
    match extract_istanbul_extra(h) {
        Err(_) => qbft_filtered_header(h),
        Ok(_) => istanbul_filtered_header(h, true),
    }
}

/// IstanbulFilteredHeader returns a filtered header which some information (like seal,
/// committed seals) are clean to fulfill the Istanbul hash rules. It returns None if the
/// extra-data cannot be decoded/encoded by rlp.
pub fn istanbul_filtered_header(h: &Header, keep_seal: bool) -> Option<Header> {
    let mut new_header = copy_header(h);
    let mut istanbul_extra = extract_istanbul_extra(&new_header).ok()?;

    if !keep_seal {
        istanbul_extra.seal = Vec::new();
    }
    istanbul_extra.committed_seal = Vec::new();

    let payload = quorum_rlp::encode(&istanbul_extra);

    new_header.extra.truncate(ISTANBUL_EXTRA_VANITY);
    new_header.extra.extend_from_slice(&payload);

    Some(new_header)
}

/// ValidatorVote of the QBFT header extradata.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ValidatorVote {
    pub recipient_address: Address,
    pub vote_type: u8,
}

impl Encodable for ValidatorVote {
    /// EncodeRLP serializes ValidatorVote into the Ethereum RLP format.
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.recipient_address.rlp_append(o);
            self.vote_type.rlp_append(o);
        });
    }
}

impl Decodable for ValidatorVote {
    /// DecodeRLP implements rlp.Decoder, and load the ValidatorVote fields from a RLP stream.
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let v = ValidatorVote { recipient_address: l.next()?, vote_type: l.next()? };
        l.finish()?;
        Ok(v)
    }
}

/// QBFTExtra represents header extradata for qbft protocol.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QBFTExtra {
    pub vanity_data: Vec<u8>,
    pub validators: Vec<Address>,
    pub vote: Option<ValidatorVote>,
    pub round: u32,
    pub committed_seal: Vec<Vec<u8>>,
}

impl Encodable for QBFTExtra {
    /// EncodeRLP serializes qist into the Ethereum RLP format. A nil vote is encoded as the
    /// empty list.
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.vanity_data.rlp_append(o);
            encode_list(o, |o| self.validators.iter().for_each(|v| v.rlp_append(o)));
            match &self.vote {
                None => o.push(0xc0),
                Some(v) => v.rlp_append(o),
            }
            self.round.rlp_append(o);
            encode_list(o, |o| self.committed_seal.iter().for_each(|s| s.rlp_append(o)));
        });
    }
}

impl Decodable for QBFTExtra {
    /// DecodeRLP implements rlp.Decoder, and load the QBFTExtra fields from a RLP stream.
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let vanity_data: Vec<u8> = l.next()?;
        let validators = quorum_rlp::decode_vec::<Address>(l.buf())?;
        // `rlp:"nil"`: an empty list decodes to a nil pointer.
        let vote = {
            let b = l.buf();
            let (kind, content, _) = quorum_rlp::split(b)?;
            if kind != quorum_rlp::Kind::Byte && content.is_empty() {
                if kind != quorum_rlp::Kind::List {
                    let got = if kind == quorum_rlp::Kind::String { "String" } else { "Byte" };
                    return Err(quorum_rlp::Error::Custom(format!(
                        "rlp: wrong kind of empty value (got {got}, want List) for *types.ValidatorVote"
                    )));
                }
                let _ = quorum_rlp::RawValue::rlp_decode(b)?;
                None
            } else {
                Some(ValidatorVote::rlp_decode(b)?)
            }
        };
        let round: u32 = l.next()?;
        let committed_seal = quorum_rlp::decode_vec::<Vec<u8>>(l.buf())?;
        l.finish()?;
        Ok(QBFTExtra { vanity_data, validators, vote, round, committed_seal })
    }
}

/// ExtractQBFTExtra extracts all values of the QBFTExtra from the header. It returns an
/// error if the extra-data can not be decoded.
pub fn extract_qbft_extra(h: &Header) -> Result<QBFTExtra, Error> {
    Ok(quorum_rlp::decode::<QBFTExtra>(&h.extra)?)
}

/// QBFTFilteredHeader returns a filtered header which some information (like committed
/// seals, round, validator vote) are clean to fulfill the Istanbul hash rules. It returns
/// None if the extra-data cannot be decoded/encoded by rlp.
pub fn qbft_filtered_header(h: &Header) -> Option<Header> {
    qbft_filtered_header_with_round(h, 0)
}

/// QBFTFilteredHeaderWithRound returns the copy of the header with round number set to the
/// given round number and commit seal set to its null value.
pub fn qbft_filtered_header_with_round(h: &Header, round: u32) -> Option<Header> {
    let mut new_header = copy_header(h);
    let mut qbft_extra = extract_qbft_extra(&new_header).ok()?;

    qbft_extra.committed_seal = Vec::new();
    qbft_extra.round = round;

    new_header.extra = quorum_rlp::encode(&qbft_extra);

    Some(new_header)
}
