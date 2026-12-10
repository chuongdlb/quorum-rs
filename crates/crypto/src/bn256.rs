//! Go `crypto/bn256` (cloudflare backend) as used by the precompiles 0x06/0x07/0x08 of
//! `core/vm/contracts.go`, including `runBn256Add`, `runBn256ScalarMul`, `runBn256Pairing`.
//!
//! Go-visible behaviour reproduced here:
//! - a coordinate `>= p` is rejected ("coordinate exceeds modulus" / "coordinate equals modulus");
//! - `(0, 0)` is the point at infinity, any other point must satisfy `y^2 = x^3 + b`
//!   ("malformed point");
//! - G2 points must additionally be in the prime-order subgroup (cloudflare's
//!   `twistPoint.IsOnCurve` multiplies by the group order), also reported as "malformed point";
//! - G2 coordinates are encoded `x.imaginary, x.real, y.imaginary, y.real`;
//! - scalars are raw unreduced 256-bit big-endian integers;
//! - pairing pairs with an infinity member are skipped.
//!
//! Backend: `substrate-bn`.

use substrate_bn::{pairing_batch, AffineG1, AffineG2, Fq, Fq2, Fr, Group, Gt, G1, G2};

/// Errors; `Display` equals the Go message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("bn256: not enough data")]
    NotEnoughData,
    #[error("bn256: coordinate exceeds modulus")]
    CoordinateExceedsModulus,
    #[error("bn256: coordinate equals modulus")]
    CoordinateEqualsModulus,
    #[error("bn256: malformed point")]
    MalformedPoint,
    /// `errBadPairingInput` of `core/vm/contracts.go`.
    #[error("bad elliptic curve pairing size")]
    BadPairingInput,
}

/// Field modulus p.
const P: [u8; 32] = [
    0x30, 0x64, 0x4e, 0x72, 0xe1, 0x31, 0xa0, 0x29, 0xb8, 0x50, 0x45, 0xb6, 0x81, 0x81, 0x58, 0x5d, 0x97,
    0x81, 0x6a, 0x91, 0x68, 0x71, 0xca, 0x8d, 0x3c, 0x20, 0x8c, 0x16, 0xd8, 0x7c, 0xfd, 0x47,
];

fn fq(b: &[u8]) -> Result<Fq, Error> {
    // big-endian comparison against p
    match b[..32].cmp(&P[..]) {
        std::cmp::Ordering::Greater => return Err(Error::CoordinateExceedsModulus),
        std::cmp::Ordering::Equal => return Err(Error::CoordinateEqualsModulus),
        std::cmp::Ordering::Less => {}
    }
    Fq::from_slice(&b[..32]).map_err(|_| Error::CoordinateExceedsModulus)
}

/// Go `G1.Unmarshal` on exactly the first 64 bytes of `m`.
pub fn unmarshal_g1(m: &[u8]) -> Result<G1, Error> {
    if m.len() < 64 {
        return Err(Error::NotEnoughData);
    }
    let x = fq(&m[0..32])?;
    let y = fq(&m[32..64])?;
    if x.is_zero() && y.is_zero() {
        return Ok(G1::zero());
    }
    AffineG1::new(x, y).map(Into::into).map_err(|_| Error::MalformedPoint)
}

/// Go `G2.Unmarshal` on the first 128 bytes of `m`.
pub fn unmarshal_g2(m: &[u8]) -> Result<G2, Error> {
    if m.len() < 128 {
        return Err(Error::NotEnoughData);
    }
    let xi = fq(&m[0..32])?;
    let xr = fq(&m[32..64])?;
    let yi = fq(&m[64..96])?;
    let yr = fq(&m[96..128])?;
    let x = Fq2::new(xr, xi);
    let y = Fq2::new(yr, yi);
    if x.is_zero() && y.is_zero() {
        return Ok(G2::zero());
    }
    AffineG2::new(x, y).map(Into::into).map_err(|_| Error::MalformedPoint)
}

/// Go `G1.Marshal`.
pub fn marshal_g1(p: G1) -> [u8; 64] {
    let mut out = [0u8; 64];
    if let Some(a) = AffineG1::from_jacobian(p) {
        a.x().to_big_endian(&mut out[..32]).expect("32 bytes");
        a.y().to_big_endian(&mut out[32..]).expect("32 bytes");
    }
    out
}

/// Go `getData(input, start, size)`: slice with zero right-padding.
fn get_data(data: &[u8], start: usize, size: usize) -> Vec<u8> {
    let len = data.len();
    let start = start.min(len);
    let end = (start + size).min(len);
    let mut v = data[start..end].to_vec();
    v.resize(size, 0);
    v
}

/// `runBn256Add`: input is zero-padded to 128 bytes (two G1 points), output 64 bytes.
pub fn run_add(input: &[u8]) -> Result<[u8; 64], Error> {
    let x = unmarshal_g1(&get_data(input, 0, 64))?;
    let y = unmarshal_g1(&get_data(input, 64, 64))?;
    Ok(marshal_g1(x + y))
}

/// `runBn256ScalarMul`: input is zero-padded to 96 bytes (G1 point, scalar), output 64 bytes.
pub fn run_scalar_mul(input: &[u8]) -> Result<[u8; 64], Error> {
    let p = unmarshal_g1(&get_data(input, 0, 64))?;
    let k = Fr::from_slice(&get_data(input, 64, 32)).expect("32 bytes");
    Ok(marshal_g1(p * k))
}

/// `runBn256Pairing`: `192 * k` bytes in, 32-byte boolean word out.
pub fn run_pairing(input: &[u8]) -> Result<[u8; 32], Error> {
    if input.len() % 192 > 0 {
        return Err(Error::BadPairingInput);
    }
    let mut pairs = Vec::with_capacity(input.len() / 192);
    for chunk in input.chunks_exact(192) {
        let c = unmarshal_g1(&chunk[..64])?;
        let t = unmarshal_g2(&chunk[64..192])?;
        // Go PairingCheck skips pairs with an infinity member.
        if c.is_zero() || t.is_zero() {
            continue;
        }
        pairs.push((c, t));
    }
    let mut out = [0u8; 32];
    if pairing_batch(&pairs) == Gt::one() {
        out[31] = 1;
    }
    Ok(out)
}
