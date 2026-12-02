//! Go `crypto/bls12381` as used by the EIP-2537 precompiles of `core/vm/contracts.go`
//! (`bls12381G1Add` .. `bls12381MapG2`, addresses 0x0a..0x12).
//!
//! One function per precompile, each taking the raw EVM input exactly like Go's `Run`:
//! [`g1_add`], [`g1_mul`], [`g1_multiexp`], [`g2_add`], [`g2_mul`], [`g2_multiexp`],
//! [`pairing`], [`map_fp_to_g1`], [`map_fp2_to_g2`]. Errors are [`Error`], whose `Display`
//! strings equal the Go error strings that surface from `Run`.
//!
//! Behaviour that matches this Go version (and differs from the final EIP-2537):
//! - add / mul / multiexp check only that coordinates are `< p` and that the point is on the
//!   curve; they do NOT check subgroup membership. `(0, 0)` encodes the point at infinity.
//! - scalars are raw 256-bit big-endian integers, not reduced mod r; for points outside the
//!   prime-order subgroup the full scalar matters, so all scalar multiplication here uses the
//!   complete group law (no GLV / endomorphism shortcuts that assume prime order).
//! - only [`pairing`] checks subgroup membership, per pair in the order: decode G1, decode G2,
//!   G1 subgroup, G2 subgroup. Pairs with an infinity point are then skipped.
//! - field elements are 64 bytes whose top 16 bytes must be zero; all top-byte checks of a
//!   point run before any `< p` check (Go `DecodePoint` order).
//!
//! The curve arithmetic uses `blst` field/point primitives: `add_or_double` (the complete
//! Jacobian addition) and `double`; scalar multiplication and the subgroup check are built
//! here on top of those two only, exactly like Go's double-and-add (`G1.MulScalar`,
//! `G1.InCorrectSubgroup` = `r * P == 0`), so they are exact for every point on the curve.

use blst::*;

/// Errors returned by the precompile functions; `Display` equals the Go error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Go `errBLS12381InvalidInputLength`.
    #[error("invalid input length")]
    InvalidInputLength,
    /// Go `errBLS12381InvalidFieldElementTopBytes` / `decodeFieldElement`.
    #[error("invalid field element top bytes")]
    InvalidFieldElementTopBytes,
    /// Go `fromBytes`: the 48-byte value is not below the field modulus.
    #[error("must be less than modulus")]
    MustBeLessThanModulus,
    /// Go `G1.FromBytes` / `G2.FromBytes`.
    #[error("point is not on curve")]
    PointNotOnCurve,
    /// Go `errBLS12381G1PointSubgroup`.
    #[error("g1 point is not on correct subgroup")]
    G1PointSubgroup,
    /// Go `errBLS12381G2PointSubgroup`.
    #[error("g2 point is not on correct subgroup")]
    G2PointSubgroup,
}

/// Encoded field element length (16 zero bytes + 48 bytes big-endian).
pub const FIELD_ELEMENT_LEN: usize = 64;
/// Encoded G1 point length.
pub const G1_POINT_LEN: usize = 128;
/// Encoded G2 point length.
pub const G2_POINT_LEN: usize = 256;
/// Scalar length.
pub const SCALAR_LEN: usize = 32;
/// G1Add input length.
pub const G1_ADD_INPUT_LEN: usize = 2 * G1_POINT_LEN;
/// G1Mul input length.
pub const G1_MUL_INPUT_LEN: usize = G1_POINT_LEN + SCALAR_LEN;
/// Length of one (point, scalar) pair of G1MultiExp.
pub const G1_MULTIEXP_PAIR_LEN: usize = G1_POINT_LEN + SCALAR_LEN;
/// G2Add input length.
pub const G2_ADD_INPUT_LEN: usize = 2 * G2_POINT_LEN;
/// G2Mul input length.
pub const G2_MUL_INPUT_LEN: usize = G2_POINT_LEN + SCALAR_LEN;
/// Length of one (point, scalar) pair of G2MultiExp.
pub const G2_MULTIEXP_PAIR_LEN: usize = G2_POINT_LEN + SCALAR_LEN;
/// Length of one (G1, G2) pair of the pairing precompile.
pub const PAIRING_PAIR_LEN: usize = G1_POINT_LEN + G2_POINT_LEN;
/// MapG1 input length.
pub const MAP_G1_INPUT_LEN: usize = FIELD_ELEMENT_LEN;
/// MapG2 input length.
pub const MAP_G2_INPUT_LEN: usize = 2 * FIELD_ELEMENT_LEN;

/// Field modulus p, big-endian.
const MODULUS: [u8; 48] = [
    0x1a, 0x01, 0x11, 0xea, 0x39, 0x7f, 0xe6, 0x9a, 0x4b, 0x1b, 0xa7, 0xb6, 0x43, 0x4b, 0xac, 0xd7,
    0x64, 0x77, 0x4b, 0x84, 0xf3, 0x85, 0x12, 0xbf, 0x67, 0x30, 0xd2, 0xa0, 0xf6, 0xb0, 0xf6, 0x24,
    0x1e, 0xab, 0xff, 0xfe, 0xb1, 0x53, 0xff, 0xff, 0xb9, 0xfe, 0xff, 0xff, 0xff, 0xff, 0xaa, 0xab,
];

/// Prime subgroup order r (Go `q`), little-endian.
const SUBGROUP_ORDER_LE: [u8; 32] = [
    0x01, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xfe, 0x5b, 0xfe, 0xff, 0x02, 0xa4, 0xbd, 0x53,
    0x05, 0xd8, 0xa1, 0x09, 0x08, 0xd8, 0x39, 0x33, 0x48, 0x7d, 0x9d, 0x29, 0x53, 0xa7, 0xed, 0x73,
];

// ---------------------------------------------------------------------------------------------
// Field element decoding / encoding
// ---------------------------------------------------------------------------------------------

/// Go `decodeFieldElement`: 64 bytes, top 16 zero; returns the low 48 bytes.
#[inline]
fn check_top_bytes(input: &[u8]) -> Result<&[u8; 48], Error> {
    debug_assert_eq!(input.len(), FIELD_ELEMENT_LEN);
    if input[..16].iter().any(|&b| b != 0) {
        return Err(Error::InvalidFieldElementTopBytes);
    }
    Ok(input[16..64].try_into().expect("48 bytes"))
}

/// Go `fromBytes`: big-endian 48 bytes, must be `< p`.
#[inline]
fn fp_from_be(bytes: &[u8; 48]) -> Result<blst_fp, Error> {
    // Lexicographic comparison of equal-length big-endian byte strings is numeric comparison.
    if bytes[..] >= MODULUS[..] {
        return Err(Error::MustBeLessThanModulus);
    }
    let mut out = blst_fp::default();
    // SAFETY: valid pointers to a blst_fp and 48 input bytes.
    unsafe { blst_fp_from_bendian(&mut out, bytes.as_ptr()) };
    Ok(out)
}

#[inline]
fn fp_to_be(out: &mut [u8], fp: &blst_fp) {
    debug_assert_eq!(out.len(), 48);
    // SAFETY: `out` has 48 bytes.
    unsafe { blst_bendian_from_fp(out.as_mut_ptr(), fp) };
}

/// Zero test of a Montgomery-form element (0 is the only element with all-zero limbs).
#[inline]
fn fp_is_zero(fp: &blst_fp) -> bool {
    fp.l.iter().all(|&l| l == 0)
}

// ---------------------------------------------------------------------------------------------
// Point decoding / encoding
// ---------------------------------------------------------------------------------------------

/// Go `G1.DecodePoint` (128 bytes): top-byte checks of x and y, then `< p` of x and y,
/// then `(0,0)` = infinity, then the on-curve check.
fn decode_g1(input: &[u8]) -> Result<blst_p1, Error> {
    debug_assert_eq!(input.len(), G1_POINT_LEN);
    let xb = check_top_bytes(&input[..64])?;
    let yb = check_top_bytes(&input[64..])?;
    let x = fp_from_be(xb)?;
    let y = fp_from_be(yb)?;
    if fp_is_zero(&x) && fp_is_zero(&y) {
        return Ok(blst_p1::default());
    }
    let aff = blst_p1_affine { x, y };
    // SAFETY: valid pointer; the affine point is not the all-zero infinity encoding.
    if !unsafe { blst_p1_affine_on_curve(&aff) } {
        return Err(Error::PointNotOnCurve);
    }
    let mut p = blst_p1::default();
    // SAFETY: valid pointers.
    unsafe { blst_p1_from_affine(&mut p, &aff) };
    Ok(p)
}

/// Go `G2.DecodePoint` (256 bytes: x.c0, x.c1, y.c0, y.c1): all four top-byte checks first,
/// then `< p` of each coordinate, then `(0,0)` = infinity, then the on-curve check.
fn decode_g2(input: &[u8]) -> Result<blst_p2, Error> {
    debug_assert_eq!(input.len(), G2_POINT_LEN);
    let x0b = check_top_bytes(&input[..64])?;
    let x1b = check_top_bytes(&input[64..128])?;
    let y0b = check_top_bytes(&input[128..192])?;
    let y1b = check_top_bytes(&input[192..])?;
    // Go decodes x.c1 before x.c0 (fp2 fromBytes); the error text is the same either way.
    let x1 = fp_from_be(x1b)?;
    let x0 = fp_from_be(x0b)?;
    let y1 = fp_from_be(y1b)?;
    let y0 = fp_from_be(y0b)?;
    if fp_is_zero(&x0) && fp_is_zero(&x1) && fp_is_zero(&y0) && fp_is_zero(&y1) {
        return Ok(blst_p2::default());
    }
    let aff = blst_p2_affine { x: blst_fp2 { fp: [x0, x1] }, y: blst_fp2 { fp: [y0, y1] } };
    // SAFETY: valid pointer; the affine point is not the all-zero infinity encoding.
    if !unsafe { blst_p2_affine_on_curve(&aff) } {
        return Err(Error::PointNotOnCurve);
    }
    let mut p = blst_p2::default();
    // SAFETY: valid pointers.
    unsafe { blst_p2_from_affine(&mut p, &aff) };
    Ok(p)
}

/// Go `G1.EncodePoint`: infinity is all zeros, otherwise affine x, y each zero-padded to 64.
fn encode_g1(p: &blst_p1) -> Vec<u8> {
    let mut out = vec![0u8; G1_POINT_LEN];
    if g1_is_inf(p) {
        return out;
    }
    let mut aff = blst_p1_affine::default();
    // SAFETY: valid pointers.
    unsafe { blst_p1_to_affine(&mut aff, p) };
    fp_to_be(&mut out[16..64], &aff.x);
    fp_to_be(&mut out[80..128], &aff.y);
    out
}

/// Go `G2.EncodePoint`: infinity is all zeros, otherwise x.c0, x.c1, y.c0, y.c1.
fn encode_g2(p: &blst_p2) -> Vec<u8> {
    let mut out = vec![0u8; G2_POINT_LEN];
    if g2_is_inf(p) {
        return out;
    }
    let mut aff = blst_p2_affine::default();
    // SAFETY: valid pointers.
    unsafe { blst_p2_to_affine(&mut aff, p) };
    fp_to_be(&mut out[16..64], &aff.x.fp[0]);
    fp_to_be(&mut out[80..128], &aff.x.fp[1]);
    fp_to_be(&mut out[144..192], &aff.y.fp[0]);
    fp_to_be(&mut out[208..256], &aff.y.fp[1]);
    out
}

#[inline]
fn g1_is_inf(p: &blst_p1) -> bool {
    fp_is_zero(&p.z)
}

#[inline]
fn g2_is_inf(p: &blst_p2) -> bool {
    fp_is_zero(&p.z.fp[0]) && fp_is_zero(&p.z.fp[1])
}

// ---------------------------------------------------------------------------------------------
// Group operations (complete group law, valid for every point on the curve)
// ---------------------------------------------------------------------------------------------

/// Minimal group interface over blst Jacobian points, used by the shared multiexp code.
trait Group: Copy + Default {
    /// `self + other`, complete (handles infinity, doubling and P + (-P)).
    fn add(&self, other: &Self) -> Self;
    /// `2 * self`.
    fn dbl(&self) -> Self;
    /// Point at infinity test.
    fn is_inf(&self) -> bool;

    /// `k * self` for a little-endian 256-bit scalar, exact for any point on the curve
    /// (including points with small-order components): left-to-right fixed 4-bit window where
    /// both the table and the accumulation use only the complete addition and doubling.
    ///
    /// blst's own `*_mult` / `*_unchecked_mult` are not used: they are only correct for
    /// points of large prime order (they returned wrong multiples of the order-3 point
    /// (0, 2) in differential tests against Go).
    fn mul_le(&self, scalar_le: &[u8; 32]) -> Self {
        let mut table = [Self::default(); 16];
        for i in 1..16 {
            table[i] = table[i - 1].add(self);
        }
        let mut acc = Self::default();
        for byte in scalar_le.iter().rev() {
            for nibble in [byte >> 4, byte & 0x0f] {
                if !acc.is_inf() {
                    acc = acc.dbl().dbl().dbl().dbl();
                }
                if nibble != 0 {
                    acc = acc.add(&table[nibble as usize]);
                }
            }
        }
        acc
    }
}

impl Group for blst_p1 {
    #[inline]
    fn add(&self, other: &Self) -> Self {
        let mut out = blst_p1::default();
        // SAFETY: valid pointers.
        unsafe { blst_p1_add_or_double(&mut out, self, other) };
        out
    }
    #[inline]
    fn dbl(&self) -> Self {
        let mut out = blst_p1::default();
        // SAFETY: valid pointers.
        unsafe { blst_p1_double(&mut out, self) };
        out
    }
    #[inline]
    fn is_inf(&self) -> bool {
        g1_is_inf(self)
    }
}

impl Group for blst_p2 {
    #[inline]
    fn add(&self, other: &Self) -> Self {
        let mut out = blst_p2::default();
        // SAFETY: valid pointers.
        unsafe { blst_p2_add_or_double(&mut out, self, other) };
        out
    }
    #[inline]
    fn dbl(&self) -> Self {
        let mut out = blst_p2::default();
        // SAFETY: valid pointers.
        unsafe { blst_p2_double(&mut out, self) };
        out
    }
    #[inline]
    fn is_inf(&self) -> bool {
        g2_is_inf(self)
    }
}

/// Go `InCorrectSubgroup`: `r * P` is the point at infinity (true for infinity itself).
#[inline]
fn in_subgroup<G: Group>(p: &G) -> bool {
    p.is_inf() || p.mul_le(&SUBGROUP_ORDER_LE).is_inf()
}

/// Big-endian 32-byte scalar (Go `new(big.Int).SetBytes`) to little-endian bytes.
#[inline]
fn scalar_le(be: &[u8]) -> [u8; 32] {
    debug_assert_eq!(be.len(), 32);
    let mut le = [0u8; 32];
    for (d, s) in le.iter_mut().zip(be.iter().rev()) {
        *d = *s;
    }
    le
}

/// `c` bits of a little-endian 256-bit scalar starting at bit `off` (bits past 255 are 0).
#[inline]
fn window_bits(le: &[u8; 32], off: usize, c: usize) -> usize {
    let mut v = 0usize;
    for i in 0..c {
        let bit = off + i;
        if bit < 256 && (le[bit / 8] >> (bit % 8)) & 1 == 1 {
            v |= 1 << i;
        }
    }
    v
}

/// sum_i k_i * P_i with the exact group law. Go uses a Pippenger bucket method with a
/// different window size; the result is the same group element.
fn multiexp<G: Group>(points: &[G], scalars: &[[u8; 32]]) -> G {
    debug_assert_eq!(points.len(), scalars.len());
    let n = points.len();
    if n <= 4 {
        let mut acc = G::default();
        for (p, s) in points.iter().zip(scalars) {
            acc = acc.add(&p.mul_le(s));
        }
        return acc;
    }
    let c: usize = match n {
        0..=15 => 3,
        16..=47 => 4,
        48..=127 => 5,
        128..=511 => 6,
        512..=2047 => 7,
        _ => 8,
    };
    let windows = 256usize.div_ceil(c);
    let mut buckets = vec![G::default(); (1 << c) - 1];
    let mut acc = G::default();
    for w in (0..windows).rev() {
        for _ in 0..c {
            acc = acc.dbl();
        }
        for b in buckets.iter_mut() {
            *b = G::default();
        }
        for (p, s) in points.iter().zip(scalars) {
            let idx = window_bits(s, w * c, c);
            if idx != 0 {
                buckets[idx - 1] = buckets[idx - 1].add(p);
            }
        }
        let mut running = G::default();
        let mut sum = G::default();
        for b in buckets.iter().rev() {
            running = running.add(b);
            sum = sum.add(&running);
        }
        acc = acc.add(&sum);
    }
    acc
}

// ---------------------------------------------------------------------------------------------
// Precompiles
// ---------------------------------------------------------------------------------------------

/// Go `bls12381G1Add.Run` (precompile 0x0a).
pub fn g1_add(input: &[u8]) -> Result<Vec<u8>, Error> {
    if input.len() != G1_ADD_INPUT_LEN {
        return Err(Error::InvalidInputLength);
    }
    let p0 = decode_g1(&input[..128])?;
    let p1 = decode_g1(&input[128..])?;
    Ok(encode_g1(&p0.add(&p1)))
}

/// Go `bls12381G1Mul.Run` (precompile 0x0b).
pub fn g1_mul(input: &[u8]) -> Result<Vec<u8>, Error> {
    if input.len() != G1_MUL_INPUT_LEN {
        return Err(Error::InvalidInputLength);
    }
    let p = decode_g1(&input[..128])?;
    Ok(encode_g1(&p.mul_le(&scalar_le(&input[128..]))))
}

/// Go `bls12381G1MultiExp.Run` (precompile 0x0c).
pub fn g1_multiexp(input: &[u8]) -> Result<Vec<u8>, Error> {
    if input.is_empty() || input.len() % G1_MULTIEXP_PAIR_LEN != 0 {
        return Err(Error::InvalidInputLength);
    }
    let k = input.len() / G1_MULTIEXP_PAIR_LEN;
    let mut points = Vec::with_capacity(k);
    let mut scalars = Vec::with_capacity(k);
    for chunk in input.chunks_exact(G1_MULTIEXP_PAIR_LEN) {
        points.push(decode_g1(&chunk[..128])?);
        scalars.push(scalar_le(&chunk[128..]));
    }
    Ok(encode_g1(&multiexp(&points, &scalars)))
}

/// Go `bls12381G2Add.Run` (precompile 0x0d).
pub fn g2_add(input: &[u8]) -> Result<Vec<u8>, Error> {
    if input.len() != G2_ADD_INPUT_LEN {
        return Err(Error::InvalidInputLength);
    }
    let p0 = decode_g2(&input[..256])?;
    let p1 = decode_g2(&input[256..])?;
    Ok(encode_g2(&p0.add(&p1)))
}

/// Go `bls12381G2Mul.Run` (precompile 0x0e).
pub fn g2_mul(input: &[u8]) -> Result<Vec<u8>, Error> {
    if input.len() != G2_MUL_INPUT_LEN {
        return Err(Error::InvalidInputLength);
    }
    let p = decode_g2(&input[..256])?;
    Ok(encode_g2(&p.mul_le(&scalar_le(&input[256..]))))
}

/// Go `bls12381G2MultiExp.Run` (precompile 0x0f).
pub fn g2_multiexp(input: &[u8]) -> Result<Vec<u8>, Error> {
    if input.is_empty() || input.len() % G2_MULTIEXP_PAIR_LEN != 0 {
        return Err(Error::InvalidInputLength);
    }
    let k = input.len() / G2_MULTIEXP_PAIR_LEN;
    let mut points = Vec::with_capacity(k);
    let mut scalars = Vec::with_capacity(k);
    for chunk in input.chunks_exact(G2_MULTIEXP_PAIR_LEN) {
        points.push(decode_g2(&chunk[..256])?);
        scalars.push(scalar_le(&chunk[256..]));
    }
    Ok(encode_g2(&multiexp(&points, &scalars)))
}

/// Go `bls12381Pairing.Run` (precompile 0x10): 32 bytes, last byte 1 iff the product of the
/// pairings is the identity of GT.
pub fn pairing(input: &[u8]) -> Result<Vec<u8>, Error> {
    if input.is_empty() || input.len() % PAIRING_PAIR_LEN != 0 {
        return Err(Error::InvalidInputLength);
    }
    let mut pairs: Vec<(blst_p1_affine, blst_p2_affine)> =
        Vec::with_capacity(input.len() / PAIRING_PAIR_LEN);
    for chunk in input.chunks_exact(PAIRING_PAIR_LEN) {
        let p1 = decode_g1(&chunk[..128])?;
        let p2 = decode_g2(&chunk[128..])?;
        let inf1 = g1_is_inf(&p1);
        let inf2 = g2_is_inf(&p2);
        // Subgroup checks (Go `InCorrectSubgroup`, true for infinity) before skipping.
        if !in_subgroup(&p1) {
            return Err(Error::G1PointSubgroup);
        }
        if !in_subgroup(&p2) {
            return Err(Error::G2PointSubgroup);
        }
        // Go `Engine.AddPair` drops pairs where either point is infinity.
        if inf1 || inf2 {
            continue;
        }
        let mut a1 = blst_p1_affine::default();
        let mut a2 = blst_p2_affine::default();
        // SAFETY: valid pointers; points are not infinity.
        unsafe {
            blst_p1_to_affine(&mut a1, &p1);
            blst_p2_to_affine(&mut a2, &p2);
        }
        pairs.push((a1, a2));
    }
    let mut out = vec![0u8; 32];
    if pairs.is_empty() {
        // Go `Engine.calculate`: the empty product is one.
        out[31] = 1;
        return Ok(out);
    }
    // SAFETY: all pointers are valid for the duration of the calls.
    let is_one = unsafe {
        let mut acc = *blst_fp12_one();
        let mut ml = acc;
        for (a1, a2) in &pairs {
            blst_miller_loop(&mut ml, a2, a1);
            let prev = acc;
            blst_fp12_mul(&mut acc, &prev, &ml);
        }
        let mut res = acc;
        blst_final_exp(&mut res, &acc);
        blst_fp12_is_one(&res)
    };
    if is_one {
        out[31] = 1;
    }
    Ok(out)
}

/// Go `bls12381MapG1.Run` (precompile 0x11): SWU map + 11-isogeny + cofactor clearing by
/// h_eff = 0xd201000000010001.
pub fn map_fp_to_g1(input: &[u8]) -> Result<Vec<u8>, Error> {
    if input.len() != MAP_G1_INPUT_LEN {
        return Err(Error::InvalidInputLength);
    }
    let u = fp_from_be(check_top_bytes(input)?)?;
    let mut p = blst_p1::default();
    // SAFETY: valid pointers; `v` null means a single field element is mapped.
    unsafe { blst_map_to_g1(&mut p, &u, core::ptr::null()) };
    Ok(encode_g1(&p))
}

/// Go `bls12381MapG2.Run` (precompile 0x12): input is c0 (64 bytes) then c1 (64 bytes);
/// SWU map + 3-isogeny + cofactor clearing by Go's `cofactorEFFG2`.
pub fn map_fp2_to_g2(input: &[u8]) -> Result<Vec<u8>, Error> {
    if input.len() != MAP_G2_INPUT_LEN {
        return Err(Error::InvalidInputLength);
    }
    let c0b = check_top_bytes(&input[..64])?;
    let c1b = check_top_bytes(&input[64..])?;
    let c1 = fp_from_be(c1b)?;
    let c0 = fp_from_be(c0b)?;
    let u = blst_fp2 { fp: [c0, c1] };
    let mut p = blst_p2::default();
    // SAFETY: valid pointers; `v` null.
    unsafe { blst_map_to_g2(&mut p, &u, core::ptr::null()) };
    Ok(encode_g2(&p))
}

/// Internal helpers exposed for consistency tests (not part of the precompile API).
#[doc(hidden)]
pub mod testing {
    use super::*;

    /// Plain MSB-first double-and-add over all 256 bits of a big-endian scalar, using only
    /// blst's complete add and double (independent of the windowed `mul_le`).
    fn reference_mul<G: Group>(p: &G, scalar_be: &[u8]) -> G {
        let mut acc = G::default();
        for byte in scalar_be {
            for i in (0..8).rev() {
                acc = acc.dbl();
                if (byte >> i) & 1 == 1 {
                    acc = acc.add(p);
                }
            }
        }
        acc
    }

    /// Reference `k * P` on G1 (encoded point, big-endian scalar).
    pub fn g1_mul_reference(point: &[u8], scalar_be: &[u8; 32]) -> Result<Vec<u8>, Error> {
        Ok(encode_g1(&reference_mul(&decode_g1(point)?, scalar_be)))
    }

    /// Reference `k * P` on G2 (encoded point, big-endian scalar).
    pub fn g2_mul_reference(point: &[u8], scalar_be: &[u8; 32]) -> Result<Vec<u8>, Error> {
        Ok(encode_g2(&reference_mul(&decode_g2(point)?, scalar_be)))
    }

    /// Sum of reference products (no bucket method, no windowing), G1 multiexp input.
    pub fn g1_multiexp_reference(input: &[u8]) -> Result<Vec<u8>, Error> {
        let mut acc = blst_p1::default();
        for chunk in input.chunks_exact(G1_MULTIEXP_PAIR_LEN) {
            acc = acc.add(&reference_mul(&decode_g1(&chunk[..128])?, &chunk[128..]));
        }
        Ok(encode_g1(&acc))
    }

    /// Sum of reference products (no bucket method, no windowing), G2 multiexp input.
    pub fn g2_multiexp_reference(input: &[u8]) -> Result<Vec<u8>, Error> {
        let mut acc = blst_p2::default();
        for chunk in input.chunks_exact(G2_MULTIEXP_PAIR_LEN) {
            acc = acc.add(&reference_mul(&decode_g2(&chunk[..256])?, &chunk[256..]));
        }
        Ok(encode_g2(&acc))
    }

    /// The subgroup check used by [`pairing`] on an encoded G1 point.
    pub fn g1_in_subgroup(point: &[u8]) -> Result<bool, Error> {
        Ok(in_subgroup(&decode_g1(point)?))
    }

    /// The subgroup check used by [`pairing`] on an encoded G2 point.
    pub fn g2_in_subgroup(point: &[u8]) -> Result<bool, Error> {
        Ok(in_subgroup(&decode_g2(point)?))
    }
}
