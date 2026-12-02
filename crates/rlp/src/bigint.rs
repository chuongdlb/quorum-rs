//! Go `*big.Int` / `big.Int` encoding (`writeBigInt`) and decoding (`decodeBigInt`) for
//! integers of any size, via `num-bigint`.

use crate::{append_uint_be, decode_bytes, Decodable, Encodable, Error, Kind, Result};
use num_bigint::{BigInt, BigUint, Sign};
use std::borrow::Cow;

const GO_BIG: &str = "*big.Int";

impl Encodable for BigUint {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        append_uint_be(out, &self.to_bytes_be());
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

/// Go `decodeBigInt`: content bytes of a string, rejecting leading zero bytes.
fn decode_big_bytes<'a>(buf: &mut &'a [u8]) -> Result<&'a [u8]> {
    let before = *buf;
    let b = decode_bytes(buf).map_err(|e| e.wrap_for(|| GO_BIG))?;
    // Reject leading zero bytes.
    if !b.is_empty() && b[0] == 0 {
        *buf = before;
        return Err(Error::CanonInt.wrap_for(|| GO_BIG));
    }
    Ok(b)
}

impl Decodable for BigUint {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_big_bytes(buf).map(BigUint::from_bytes_be)
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Borrowed(GO_BIG)
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

impl Decodable for BigInt {
    /// Always non-negative (RLP has no sign).
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_big_bytes(buf).map(|b| BigInt::from_bytes_be(Sign::Plus, b))
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Borrowed(GO_BIG)
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

/// Go `writeBigInt`: appends `i`; negative numbers are rejected with
/// "rlp: cannot encode negative *big.Int" (nothing is appended).
pub fn append_big_int(out: &mut Vec<u8>, i: &BigInt) -> Result<()> {
    if i.sign() == Sign::Minus {
        return Err(Error::NegativeBigInt);
    }
    append_uint_be(out, &i.magnitude().to_bytes_be());
    Ok(())
}

/// Go `EncodeToBytes(*big.Int)`.
pub fn encode_big_int(i: &BigInt) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    append_big_int(&mut out, i)?;
    Ok(out)
}
