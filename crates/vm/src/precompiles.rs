//! Port of the precompiled contracts of `core/vm/contracts.go`.
//!
//! PLACEHOLDER: temporary stand-ins so the crate builds; replaced by the full port.

use crate::contracts::PrecompiledContract;
use crate::errors::VmError;

macro_rules! placeholder {
    ($($name:ident),*) => { $(
        pub struct $name;
        impl PrecompiledContract for $name {
            fn required_gas(&self, _input: &[u8]) -> u64 { 0 }
            fn run(&self, _input: &[u8]) -> Result<Vec<u8>, VmError> { Err(VmError::other("precompile not ported yet")) }
        }
    )* };
}

placeholder!(
    Ecrecover,
    Sha256Hash,
    Ripemd160Hash,
    DataCopy,
    Bn256AddByzantium,
    Bn256ScalarMulByzantium,
    Bn256PairingByzantium,
    Bn256AddIstanbul,
    Bn256ScalarMulIstanbul,
    Bn256PairingIstanbul,
    Blake2F,
    Bls12381G1Add,
    Bls12381G1Mul,
    Bls12381G1MultiExp,
    Bls12381G2Add,
    Bls12381G2Mul,
    Bls12381G2MultiExp,
    Bls12381Pairing,
    Bls12381MapG1,
    Bls12381MapG2
);

pub struct BigModExp {
    pub eip2565: bool,
}
impl PrecompiledContract for BigModExp {
    fn required_gas(&self, _input: &[u8]) -> u64 {
        0
    }
    fn run(&self, _input: &[u8]) -> Result<Vec<u8>, VmError> {
        Err(VmError::other("precompile not ported yet"))
    }
}
