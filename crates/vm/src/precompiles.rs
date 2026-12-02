//! Port of the precompiled contract implementations of `core/vm/contracts.go`
//! (the address -> contract tables live in `contracts.rs`).

use crate::common::{all_zero, copy_padded};
use crate::contracts::PrecompiledContract;
use crate::errors::VmError;
use num_bigint::BigUint;
use num_traits::Zero;
use quorum_common::{keccak256, U256};
use quorum_crypto::{blake2b, bls12381, bn256};
use quorum_params::*;
use ripemd::Ripemd160;
use sha2::{Digest, Sha256};

/// `uint64(len(input)+31)/32`, the number of 32 byte words of `len` bytes.
#[inline(always)]
fn words(len: usize) -> u64 {
    (len as u64).wrapping_add(31) / 32
}

// ---------------------------------------------------------------------------------------------
// ecrecover

/// ECRECOVER implemented as a native contract.
pub struct Ecrecover;

impl PrecompiledContract for Ecrecover {
    fn required_gas(&self, _input: &[u8]) -> u64 {
        ECRECOVER_GAS
    }

    fn run(&self, input: &[u8]) -> Result<Vec<u8>, VmError> {
        const EC_RECOVER_INPUT_LENGTH: usize = 128;

        // `common.RightPadBytes(input, 128)` on the stack (never modifies `input`).
        let mut buf = [0u8; EC_RECOVER_INPUT_LENGTH];
        let n = input.len().min(EC_RECOVER_INPUT_LENGTH);
        buf[..n].copy_from_slice(&input[..n]);
        // "input" is (hash, v, r, s), each 32 bytes
        // but for ecrecover we want (r, s, v)

        let r = U256::from_be_bytes::<32>(buf[64..96].try_into().unwrap());
        let s = U256::from_be_bytes::<32>(buf[96..128].try_into().unwrap());
        let v = buf[63].wrapping_sub(27);

        // tighter sig s values input homestead only apply to tx sigs
        if !all_zero(&buf[32..63]) || !quorum_crypto::validate_signature_values(v, &r, &s, false) {
            return Ok(Vec::new());
        }
        // We must make sure not to modify the 'input', so placing the 'v' along with
        // the signature needs to be done on a new allocation
        let mut sig = [0u8; 65];
        sig[..64].copy_from_slice(&buf[64..128]);
        sig[64] = v;
        // v needs to be at the end for libsecp256k1
        let pub_key = match quorum_crypto::ecrecover(&buf[..32], &sig) {
            Ok(k) => k,
            // make sure the public key is a valid one
            Err(_) => return Ok(Vec::new()),
        };

        // the first byte of pubkey is bitcoin heritage
        let mut out = vec![0u8; 32];
        out[12..].copy_from_slice(&keccak256(&pub_key[1..]).0[12..]);
        Ok(out)
    }
}

// ---------------------------------------------------------------------------------------------
// sha256 / ripemd160 / identity

/// SHA256 implemented as a native contract.
pub struct Sha256Hash;

impl PrecompiledContract for Sha256Hash {
    /// This method does not require any overflow checking as the input size gas costs
    /// required for anything significant is so high it's impossible to pay for.
    fn required_gas(&self, input: &[u8]) -> u64 {
        words(input.len()).wrapping_mul(SHA256_PER_WORD_GAS).wrapping_add(SHA256_BASE_GAS)
    }
    fn run(&self, input: &[u8]) -> Result<Vec<u8>, VmError> {
        Ok(Sha256::digest(input).to_vec())
    }
}

/// RIPEMD160 implemented as a native contract.
pub struct Ripemd160Hash;

impl PrecompiledContract for Ripemd160Hash {
    fn required_gas(&self, input: &[u8]) -> u64 {
        words(input.len()).wrapping_mul(RIPEMD160_PER_WORD_GAS).wrapping_add(RIPEMD160_BASE_GAS)
    }
    fn run(&self, input: &[u8]) -> Result<Vec<u8>, VmError> {
        let digest = Ripemd160::digest(input);
        let mut out = vec![0u8; 32];
        out[12..].copy_from_slice(&digest);
        Ok(out)
    }
}

/// data copy implemented as a native contract.
pub struct DataCopy;

impl PrecompiledContract for DataCopy {
    fn required_gas(&self, input: &[u8]) -> u64 {
        words(input.len()).wrapping_mul(IDENTITY_PER_WORD_GAS).wrapping_add(IDENTITY_BASE_GAS)
    }
    fn run(&self, input: &[u8]) -> Result<Vec<u8>, VmError> {
        Ok(input.to_vec())
    }
}

// ---------------------------------------------------------------------------------------------
// bigModExp

/// bigModExp implements a native big integer exponential modular operation.
pub struct BigModExp {
    pub eip2565: bool,
}

/// The 32 byte word of `input` at `start`, zero padded on the right (`getData(input, start, 32)`).
#[inline]
fn word_at(input: &[u8], start: usize) -> [u8; 32] {
    let mut w = [0u8; 32];
    copy_padded(input, start as u64, &mut w);
    w
}

/// `new(big.Int).SetBytes(getData(data, start, size))`; borrows when the range is inside `data`.
fn big_at(data: &[u8], start: u64, size: u64) -> BigUint {
    let len = data.len() as u64;
    let s = start.min(len);
    let end = s.saturating_add(size).min(len);
    if end - s == size {
        BigUint::from_bytes_be(&data[s as usize..end as usize])
    } else {
        let mut v = vec![0u8; size as usize];
        copy_padded(data, start, &mut v);
        BigUint::from_bytes_be(&v)
    }
}

/// Bit length of the big endian number made of `getData(input, start, size)` for `size <= 32`.
fn head_bit_len(input: &[u8], start: u64, size: usize) -> u64 {
    let mut buf = [0u8; 32];
    copy_padded(input, start, &mut buf[..size]);
    match buf[..size].iter().position(|&b| b != 0) {
        None => 0,
        Some(i) => ((size - i) as u64) * 8 - buf[i].leading_zeros() as u64,
    }
}

impl BigModExp {
    /// Exact big integer evaluation of Go's `RequiredGas` (arbitrary length words).
    fn required_gas_big(&self, input: &[u8]) -> u64 {
        let base_len = BigUint::from_bytes_be(&word_at(input, 0));
        let exp_len = BigUint::from_bytes_be(&word_at(input, 32));
        let mod_len = BigUint::from_bytes_be(&word_at(input, 64));
        let rest: &[u8] = if input.len() > 96 { &input[96..] } else { &[] };
        let big32 = BigUint::from(32u32);
        // Retrieve the head 32 bytes of exp for the adjusted exponent length
        let exp_head_bits: u64 = if BigUint::from(rest.len()) <= base_len {
            0
        } else {
            // base_len < rest.len(), so it fits in u64 (and usize); exp_len <= 32 or capped to 32.
            let bl = base_len.iter_u64_digits().next().unwrap_or(0);
            let size = if exp_len > big32 { 32 } else { exp_len.iter_u64_digits().next().unwrap_or(0) as usize };
            head_bit_len(rest, bl, size)
        };
        // Calculate the adjusted exponent length
        let msb: u64 = exp_head_bits.saturating_sub(1);
        let mut adj_exp_len = BigUint::zero();
        if exp_len > big32 {
            adj_exp_len = (&exp_len - &big32) * 8u32;
        }
        adj_exp_len += msb;
        // Calculate the gas cost of the operation
        let mut gas = if mod_len > base_len { mod_len } else { base_len };
        let adj = if adj_exp_len > BigUint::from(1u32) { adj_exp_len } else { BigUint::from(1u32) };
        if self.eip2565 {
            // ceiling(x/8)^2 * max(adjExpLen, 1) / GQUADDIVISOR(3), minimum 200
            gas += 7u32;
            gas /= 8u32;
            gas = &gas * &gas;
            gas *= adj;
            gas /= 3u32;
            if gas.bits() > 64 {
                return u64::MAX;
            }
            let g = gas.iter_u64_digits().next().unwrap_or(0);
            return g.max(200);
        }
        // EIP-198 multComplexity
        let gas = if gas <= BigUint::from(64u32) {
            &gas * &gas
        } else if gas <= BigUint::from(1024u32) {
            (&gas * &gas) / 4u32 + (&gas * 96u32 - 3072u32)
        } else {
            (&gas * &gas) / 16u32 + (&gas * 480u32 - 199680u32)
        };
        let gas = (gas * adj) / 20u32;
        if gas.bits() > 64 {
            return u64::MAX;
        }
        gas.iter_u64_digits().next().unwrap_or(0)
    }

    /// `required_gas_big` for the common case where all three length words are below 2^32,
    /// where every intermediate fits in u128.
    fn required_gas_small(&self, input: &[u8], base_len: u64, exp_len: u64, mod_len: u64) -> u64 {
        let rest: &[u8] = if input.len() > 96 { &input[96..] } else { &[] };
        let exp_head_bits: u64 = if (rest.len() as u64) <= base_len {
            0
        } else {
            let size = if exp_len > 32 { 32 } else { exp_len as usize };
            head_bit_len(rest, base_len, size)
        };
        let msb = exp_head_bits.saturating_sub(1) as u128;
        let mut adj_exp_len: u128 = 0;
        if exp_len > 32 {
            adj_exp_len = 8 * (exp_len as u128 - 32);
        }
        adj_exp_len += msb;
        let x = mod_len.max(base_len) as u128;
        let adj = adj_exp_len.max(1);
        if self.eip2565 {
            let w = (x + 7) / 8;
            let gas = (w * w * adj) / 3;
            if gas > u64::MAX as u128 {
                return u64::MAX;
            }
            return (gas as u64).max(200);
        }
        let c = if x <= 64 {
            x * x
        } else if x <= 1024 {
            x * x / 4 + (96 * x - 3072)
        } else {
            x * x / 16 + (480 * x - 199680)
        };
        let gas = c * adj / 20;
        if gas > u64::MAX as u128 {
            return u64::MAX;
        }
        gas as u64
    }
}

impl PrecompiledContract for BigModExp {
    fn required_gas(&self, input: &[u8]) -> u64 {
        let bw = word_at(input, 0);
        let ew = word_at(input, 32);
        let mw = word_at(input, 64);
        let small = |w: &[u8; 32]| w[..28].iter().all(|&b| b == 0);
        if small(&bw) && small(&ew) && small(&mw) {
            let l = |w: &[u8; 32]| u32::from_be_bytes(w[28..].try_into().unwrap()) as u64;
            return self.required_gas_small(input, l(&bw), l(&ew), l(&mw));
        }
        self.required_gas_big(input)
    }

    fn run(&self, input: &[u8]) -> Result<Vec<u8>, VmError> {
        // `new(big.Int).SetBytes(word).Uint64()` is the low 64 bits.
        let low64 = |w: [u8; 32]| u64::from_be_bytes(w[24..].try_into().unwrap());
        let base_len = low64(word_at(input, 0));
        let exp_len = low64(word_at(input, 32));
        let mod_len = low64(word_at(input, 64));
        let input: &[u8] = if input.len() > 96 { &input[96..] } else { &[] };
        // Handle a special case when both the base and mod length is zero
        if base_len == 0 && mod_len == 0 {
            return Ok(Vec::new());
        }
        // Retrieve the operands and execute the exponentiation
        let base = big_at(input, 0, base_len);
        let exp = big_at(input, base_len, exp_len);
        let modulus = big_at(input, base_len.wrapping_add(exp_len), mod_len);
        let mod_len = mod_len as usize;
        let mut out = vec![0u8; mod_len];
        if modulus.is_zero() {
            // Modulo 0 is undefined, return zero
            return Ok(out);
        }
        let res = base.modpow(&exp, &modulus);
        if !res.is_zero() {
            let b = res.to_bytes_be();
            let n = b.len();
            out[mod_len - n..].copy_from_slice(&b);
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------------------------
// bn256

fn bn_err(e: bn256::Error) -> VmError {
    VmError::other(e.to_string())
}

/// bn256Add implementing a native elliptic curve point addition conforming to Istanbul rules.
pub struct Bn256AddIstanbul;
impl PrecompiledContract for Bn256AddIstanbul {
    fn required_gas(&self, _input: &[u8]) -> u64 {
        BN256_ADD_GAS_ISTANBUL
    }
    fn run(&self, input: &[u8]) -> Result<Vec<u8>, VmError> {
        bn256::run_add(input).map(|o| o.to_vec()).map_err(bn_err)
    }
}

/// bn256Add conforming to Byzantium consensus rules.
pub struct Bn256AddByzantium;
impl PrecompiledContract for Bn256AddByzantium {
    fn required_gas(&self, _input: &[u8]) -> u64 {
        BN256_ADD_GAS_BYZANTIUM
    }
    fn run(&self, input: &[u8]) -> Result<Vec<u8>, VmError> {
        bn256::run_add(input).map(|o| o.to_vec()).map_err(bn_err)
    }
}

/// bn256ScalarMul conforming to Istanbul consensus rules.
pub struct Bn256ScalarMulIstanbul;
impl PrecompiledContract for Bn256ScalarMulIstanbul {
    fn required_gas(&self, _input: &[u8]) -> u64 {
        BN256_SCALAR_MUL_GAS_ISTANBUL
    }
    fn run(&self, input: &[u8]) -> Result<Vec<u8>, VmError> {
        bn256::run_scalar_mul(input).map(|o| o.to_vec()).map_err(bn_err)
    }
}

/// bn256ScalarMul conforming to Byzantium consensus rules.
pub struct Bn256ScalarMulByzantium;
impl PrecompiledContract for Bn256ScalarMulByzantium {
    fn required_gas(&self, _input: &[u8]) -> u64 {
        BN256_SCALAR_MUL_GAS_BYZANTIUM
    }
    fn run(&self, input: &[u8]) -> Result<Vec<u8>, VmError> {
        bn256::run_scalar_mul(input).map(|o| o.to_vec()).map_err(bn_err)
    }
}

/// bn256Pairing conforming to Istanbul consensus rules.
pub struct Bn256PairingIstanbul;
impl PrecompiledContract for Bn256PairingIstanbul {
    fn required_gas(&self, input: &[u8]) -> u64 {
        BN256_PAIRING_BASE_GAS_ISTANBUL
            .wrapping_add((input.len() / 192) as u64 * BN256_PAIRING_PER_POINT_GAS_ISTANBUL)
    }
    fn run(&self, input: &[u8]) -> Result<Vec<u8>, VmError> {
        bn256::run_pairing(input).map(|o| o.to_vec()).map_err(bn_err)
    }
}

/// bn256Pairing conforming to Byzantium consensus rules.
pub struct Bn256PairingByzantium;
impl PrecompiledContract for Bn256PairingByzantium {
    fn required_gas(&self, input: &[u8]) -> u64 {
        BN256_PAIRING_BASE_GAS_BYZANTIUM
            .wrapping_add((input.len() / 192) as u64 * BN256_PAIRING_PER_POINT_GAS_BYZANTIUM)
    }
    fn run(&self, input: &[u8]) -> Result<Vec<u8>, VmError> {
        bn256::run_pairing(input).map(|o| o.to_vec()).map_err(bn_err)
    }
}

// ---------------------------------------------------------------------------------------------
// blake2F

/// EIP-152 blake2b `F` precompile.
pub struct Blake2F;

const BLAKE2F_INPUT_LENGTH: usize = 213;

impl PrecompiledContract for Blake2F {
    fn required_gas(&self, input: &[u8]) -> u64 {
        // If the input is malformed, we can't calculate the gas, return 0 and let the
        // actual call choke and fault.
        if input.len() != BLAKE2F_INPUT_LENGTH {
            return 0;
        }
        u32::from_be_bytes(input[0..4].try_into().unwrap()) as u64
    }

    fn run(&self, input: &[u8]) -> Result<Vec<u8>, VmError> {
        blake2b::run_f_precompile(input).map(|o| o.to_vec()).map_err(|e| match e {
            blake2b::PrecompileError::InvalidInputLength => VmError::other("invalid input length"),
            blake2b::PrecompileError::InvalidFinalFlag => VmError::other("invalid final flag"),
        })
    }
}

// ---------------------------------------------------------------------------------------------
// bls12381 (EIP-2537)

/// Discount for `k >= 1` pairs of the multi exp contracts.
#[inline]
fn bls_multi_exp_discount(k: usize) -> u64 {
    let d_len = BLS12381_MULTI_EXP_DISCOUNT_TABLE.len();
    if k < d_len {
        BLS12381_MULTI_EXP_DISCOUNT_TABLE[k - 1]
    } else {
        BLS12381_MULTI_EXP_DISCOUNT_TABLE[d_len - 1]
    }
}

/// `Run` of a BLS contract: the `quorum_crypto::bls12381` function takes the raw EVM input and
/// returns Go's output bytes / error value (including the `errBLS12381*` texts).
macro_rules! bls_run {
    ($f:path) => {
        fn run(&self, input: &[u8]) -> Result<Vec<u8>, VmError> {
            $f(input).map_err(|e| VmError::other(e.to_string()))
        }
    };
}

/// bls12381G1Add implements EIP-2537 G1Add precompile.
pub struct Bls12381G1Add;
impl PrecompiledContract for Bls12381G1Add {
    fn required_gas(&self, _input: &[u8]) -> u64 {
        BLS12381_G1_ADD_GAS
    }
    bls_run!(bls12381::g1_add);
}

/// bls12381G1Mul implements EIP-2537 G1Mul precompile.
pub struct Bls12381G1Mul;
impl PrecompiledContract for Bls12381G1Mul {
    fn required_gas(&self, _input: &[u8]) -> u64 {
        BLS12381_G1_MUL_GAS
    }
    bls_run!(bls12381::g1_mul);
}

/// bls12381G1MultiExp implements EIP-2537 G1MultiExp precompile.
pub struct Bls12381G1MultiExp;
impl PrecompiledContract for Bls12381G1MultiExp {
    fn required_gas(&self, input: &[u8]) -> u64 {
        // Calculate G1 point, scalar value pair length
        let k = input.len() / 160;
        if k == 0 {
            // Return 0 gas for small input length
            return 0;
        }
        // Calculate gas and return the result
        (k as u64).wrapping_mul(BLS12381_G1_MUL_GAS).wrapping_mul(bls_multi_exp_discount(k)) / 1000
    }
    bls_run!(bls12381::g1_multiexp);
}

/// bls12381G2Add implements EIP-2537 G2Add precompile.
pub struct Bls12381G2Add;
impl PrecompiledContract for Bls12381G2Add {
    fn required_gas(&self, _input: &[u8]) -> u64 {
        BLS12381_G2_ADD_GAS
    }
    bls_run!(bls12381::g2_add);
}

/// bls12381G2Mul implements EIP-2537 G2Mul precompile.
pub struct Bls12381G2Mul;
impl PrecompiledContract for Bls12381G2Mul {
    fn required_gas(&self, _input: &[u8]) -> u64 {
        BLS12381_G2_MUL_GAS
    }
    bls_run!(bls12381::g2_mul);
}

/// bls12381G2MultiExp implements EIP-2537 G2MultiExp precompile.
pub struct Bls12381G2MultiExp;
impl PrecompiledContract for Bls12381G2MultiExp {
    fn required_gas(&self, input: &[u8]) -> u64 {
        // Calculate G2 point, scalar value pair length
        let k = input.len() / 288;
        if k == 0 {
            // Return 0 gas for small input length
            return 0;
        }
        (k as u64).wrapping_mul(BLS12381_G2_MUL_GAS).wrapping_mul(bls_multi_exp_discount(k)) / 1000
    }
    bls_run!(bls12381::g2_multiexp);
}

/// bls12381Pairing implements EIP-2537 Pairing precompile.
pub struct Bls12381Pairing;
impl PrecompiledContract for Bls12381Pairing {
    fn required_gas(&self, input: &[u8]) -> u64 {
        BLS12381_PAIRING_BASE_GAS.wrapping_add((input.len() / 384) as u64 * BLS12381_PAIRING_PER_PAIR_GAS)
    }
    bls_run!(bls12381::pairing);
}

/// bls12381MapG1 implements EIP-2537 MapG1 precompile.
pub struct Bls12381MapG1;
impl PrecompiledContract for Bls12381MapG1 {
    fn required_gas(&self, _input: &[u8]) -> u64 {
        BLS12381_MAP_G1_GAS
    }
    bls_run!(bls12381::map_fp_to_g1);
}

/// bls12381MapG2 implements EIP-2537 MapG2 precompile.
pub struct Bls12381MapG2;
impl PrecompiledContract for Bls12381MapG2 {
    fn required_gas(&self, _input: &[u8]) -> u64 {
        BLS12381_MAP_G2_GAS
    }
    bls_run!(bls12381::map_fp2_to_g2);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The u128 fast path of `BigModExp::required_gas` must agree with the big integer path.
    #[test]
    fn modexp_gas_fast_equals_big() {
        let mut seed = 0x9e3779b97f4a7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..20000 {
            let pick = |n: u64| -> u64 {
                match n % 6 {
                    0 => n % 4,
                    1 => n % 70,
                    2 => n % 1100,
                    3 => n % 100_000,
                    4 => n % (1 << 32),
                    _ => (1u64 << 32) - 1 - (n % 3),
                }
            };
            let bl = pick(next());
            let el = pick(next());
            let ml = pick(next());
            let extra = (next() % 300) as usize;
            let mut input = vec![0u8; 96 + extra];
            for (i, l) in [bl, el, ml].iter().enumerate() {
                input[i * 32 + 24..i * 32 + 32].copy_from_slice(&l.to_be_bytes());
            }
            for b in input[96..].iter_mut() {
                *b = if next() % 3 == 0 { 0 } else { next() as u8 };
            }
            let cut = (next() % (input.len() as u64 + 1)) as usize;
            if next() % 2 == 0 {
                input.truncate(cut);
            }
            for e in [false, true] {
                let c = BigModExp { eip2565: e };
                let a = c.required_gas_big(&input);
                let bw = word_at(&input, 0);
                let ew = word_at(&input, 32);
                let mw = word_at(&input, 64);
                let l = |w: &[u8; 32]| u64::from_be_bytes(w[24..].try_into().unwrap());
                let b = c.required_gas_small(&input, l(&bw), l(&ew), l(&mw));
                assert_eq!(a, b, "eip2565={e} bl={} el={} ml={} len={}", l(&bw), l(&ew), l(&mw), input.len());
            }
        }
    }
}
