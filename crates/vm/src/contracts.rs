//! Port of `core/vm/contracts.go`: the precompiled contract sets.

use crate::common::all_zero;
use crate::errors::VmError;
use crate::precompiles::*;
use quorum_common::{keccak256, Address};
use quorum_params::*;

pub use crate::contracts_quorum::{run_quorum_precompiled_contract, QuorumPrecompiledContract};

/// PrecompiledContract is the basic interface for native contracts. The implementation
/// requires a deterministic gas count based on the input size of the Run method of the
/// contract.
pub trait PrecompiledContract: Sync {
    /// RequiredPrice calculates the contract gas use
    fn required_gas(&self, input: &[u8]) -> u64;
    /// Run runs the precompiled contract
    fn run(&self, input: &[u8]) -> Result<Vec<u8>, VmError>;
}

/// `common.BytesToAddress([]byte{n})`.
pub const fn precompile_address(n: u8) -> Address {
    let mut a = [0u8; 20];
    a[19] = n;
    Address(a)
}

static ECRECOVER: Ecrecover = Ecrecover;
static SHA256: Sha256Hash = Sha256Hash;
static RIPEMD160: Ripemd160Hash = Ripemd160Hash;
static DATA_COPY: DataCopy = DataCopy;
static BIG_MOD_EXP_BYZANTIUM: BigModExp = BigModExp { eip2565: false };
static BIG_MOD_EXP_BERLIN: BigModExp = BigModExp { eip2565: true };
static BN256_ADD_BYZANTIUM: Bn256AddByzantium = Bn256AddByzantium;
static BN256_SCALAR_MUL_BYZANTIUM: Bn256ScalarMulByzantium = Bn256ScalarMulByzantium;
static BN256_PAIRING_BYZANTIUM: Bn256PairingByzantium = Bn256PairingByzantium;
static BN256_ADD_ISTANBUL: Bn256AddIstanbul = Bn256AddIstanbul;
static BN256_SCALAR_MUL_ISTANBUL: Bn256ScalarMulIstanbul = Bn256ScalarMulIstanbul;
static BN256_PAIRING_ISTANBUL: Bn256PairingIstanbul = Bn256PairingIstanbul;
static BLAKE2F: Blake2F = Blake2F;
static BLS12381_G1_ADD: Bls12381G1Add = Bls12381G1Add;
static BLS12381_G1_MUL: Bls12381G1Mul = Bls12381G1Mul;
static BLS12381_G1_MULTI_EXP: Bls12381G1MultiExp = Bls12381G1MultiExp;
static BLS12381_G2_ADD: Bls12381G2Add = Bls12381G2Add;
static BLS12381_G2_MUL: Bls12381G2Mul = Bls12381G2Mul;
static BLS12381_G2_MULTI_EXP: Bls12381G2MultiExp = Bls12381G2MultiExp;
static BLS12381_PAIRING: Bls12381Pairing = Bls12381Pairing;
static BLS12381_MAP_G1: Bls12381MapG1 = Bls12381MapG1;
static BLS12381_MAP_G2: Bls12381MapG2 = Bls12381MapG2;

/// `PrecompiledContractsHomestead`: the default set used in the Frontier and Homestead releases.
pub fn precompiled_contracts_homestead(addr: &Address) -> Option<&'static dyn PrecompiledContract> {
    match addr.0[19] {
        _ if addr.0[..19] != [0u8; 19] => None,
        1 => Some(&ECRECOVER),
        2 => Some(&SHA256),
        3 => Some(&RIPEMD160),
        4 => Some(&DATA_COPY),
        _ => None,
    }
}

/// `PrecompiledContractsByzantium`.
pub fn precompiled_contracts_byzantium(addr: &Address) -> Option<&'static dyn PrecompiledContract> {
    if addr.0[..19] != [0u8; 19] {
        return None;
    }
    match addr.0[19] {
        1 => Some(&ECRECOVER),
        2 => Some(&SHA256),
        3 => Some(&RIPEMD160),
        4 => Some(&DATA_COPY),
        5 => Some(&BIG_MOD_EXP_BYZANTIUM),
        6 => Some(&BN256_ADD_BYZANTIUM),
        7 => Some(&BN256_SCALAR_MUL_BYZANTIUM),
        8 => Some(&BN256_PAIRING_BYZANTIUM),
        _ => None,
    }
}

/// `PrecompiledContractsIstanbul`.
pub fn precompiled_contracts_istanbul(addr: &Address) -> Option<&'static dyn PrecompiledContract> {
    if addr.0[..19] != [0u8; 19] {
        return None;
    }
    match addr.0[19] {
        1 => Some(&ECRECOVER),
        2 => Some(&SHA256),
        3 => Some(&RIPEMD160),
        4 => Some(&DATA_COPY),
        5 => Some(&BIG_MOD_EXP_BYZANTIUM),
        6 => Some(&BN256_ADD_ISTANBUL),
        7 => Some(&BN256_SCALAR_MUL_ISTANBUL),
        8 => Some(&BN256_PAIRING_ISTANBUL),
        9 => Some(&BLAKE2F),
        _ => None,
    }
}

/// `PrecompiledContractsBerlin`.
pub fn precompiled_contracts_berlin(addr: &Address) -> Option<&'static dyn PrecompiledContract> {
    if addr.0[..19] != [0u8; 19] {
        return None;
    }
    match addr.0[19] {
        1 => Some(&ECRECOVER),
        2 => Some(&SHA256),
        3 => Some(&RIPEMD160),
        4 => Some(&DATA_COPY),
        5 => Some(&BIG_MOD_EXP_BERLIN),
        6 => Some(&BN256_ADD_ISTANBUL),
        7 => Some(&BN256_SCALAR_MUL_ISTANBUL),
        8 => Some(&BN256_PAIRING_ISTANBUL),
        9 => Some(&BLAKE2F),
        _ => None,
    }
}

/// `PrecompiledContractsBLS`: the set of pre-compiled contracts specified in EIP-2537. These
/// are exported for testing purposes.
pub fn precompiled_contracts_bls(addr: &Address) -> Option<&'static dyn PrecompiledContract> {
    if addr.0[..19] != [0u8; 19] {
        return None;
    }
    match addr.0[19] {
        10 => Some(&BLS12381_G1_ADD),
        11 => Some(&BLS12381_G1_MUL),
        12 => Some(&BLS12381_G1_MULTI_EXP),
        13 => Some(&BLS12381_G2_ADD),
        14 => Some(&BLS12381_G2_MUL),
        15 => Some(&BLS12381_G2_MULTI_EXP),
        16 => Some(&BLS12381_PAIRING),
        17 => Some(&BLS12381_MAP_G1),
        18 => Some(&BLS12381_MAP_G2),
        _ => None,
    }
}

/// The precompile at `addr` for the fork selected by `rules` (`EVM.precompile`).
pub fn precompile_for_rules(rules: &Rules, addr: &Address) -> Option<&'static dyn PrecompiledContract> {
    if rules.is_berlin {
        precompiled_contracts_berlin(addr)
    } else if rules.is_istanbul {
        precompiled_contracts_istanbul(addr)
    } else if rules.is_byzantium {
        precompiled_contracts_byzantium(addr)
    } else {
        precompiled_contracts_homestead(addr)
    }
}

/// Quorum precompile lookup (only when the privacy precompile is enabled).
pub fn quorum_precompile_for_rules(addr: &Address) -> Option<&'static dyn QuorumPrecompiledContract> {
    crate::contracts_quorum::quorum_precompiled_contract_at(addr)
}

/// `PrecompiledAddressesHomestead` ...: the addresses of each set.
pub fn precompiled_addresses_homestead() -> Vec<Address> {
    (1..=4).map(precompile_address).collect()
}
pub fn precompiled_addresses_byzantium() -> Vec<Address> {
    (1..=8).map(precompile_address).collect()
}
pub fn precompiled_addresses_istanbul() -> Vec<Address> {
    (1..=9).map(precompile_address).collect()
}
pub fn precompiled_addresses_berlin() -> Vec<Address> {
    (1..=9).map(precompile_address).collect()
}

/// ActivePrecompiles returns the precompiles enabled with the current configuration.
pub fn active_precompiles(rules: &Rules) -> Vec<Address> {
    let mut result = if rules.is_berlin {
        precompiled_addresses_berlin()
    } else if rules.is_istanbul {
        precompiled_addresses_istanbul()
    } else if rules.is_byzantium {
        precompiled_addresses_byzantium()
    } else {
        precompiled_addresses_homestead()
    };
    if rules.is_privacy_precompile {
        result.push(crate::ext::quorum_common_privacy_precompile_address());
    }
    result
}

/// RunPrecompiledContract runs and evaluates the output of a precompiled contract.
/// It returns
/// - the returned bytes,
/// - the _remaining_ gas,
/// - any error that occurred
pub fn run_precompiled_contract(p: &dyn PrecompiledContract, input: &[u8], supplied_gas: u64) -> (Vec<u8>, u64, Option<VmError>) {
    let gas_cost = p.required_gas(input);
    if supplied_gas < gas_cost {
        return (Vec::new(), 0, Some(VmError::OutOfGas));
    }
    let supplied_gas = supplied_gas - gas_cost;
    match p.run(input) {
        Ok(output) => (output, supplied_gas, None),
        // Go returns whatever the contract returned together with the error (nil in all cases)
        Err(e) => (Vec::new(), supplied_gas, Some(e)),
    }
}

#[allow(dead_code)]
fn _unused() {
    let _ = (all_zero(&[]), keccak256(&[]), ECRECOVER_GAS);
}
