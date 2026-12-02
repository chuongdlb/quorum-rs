//! Port of `params/protocol_params.go`, `denomination.go`, `network_params.go`, `quorum.go`.

#![allow(clippy::unreadable_literal)]

// these are original values from upstream Geth, used in ethash consensus
pub const ORIGINAL_MIN_GAS_LIMIT: u64 = 5000; // The bound divisor of the gas limit, used in update calculations.
pub const ORIGINAL_GAS_LIMIT_BOUND_DIVISOR: u64 = 1024; // Minimum the gas limit may ever be.

// modified values for Quorum
pub const GAS_LIMIT_BOUND_DIVISOR: u64 = 4096; // The bound divisor of the gas limit, used in update calculations.
pub const DEFAULT_MIN_GAS_LIMIT: u64 = 700000000; // Minimum the gas limit may ever be.
pub const GENESIS_GAS_LIMIT: u64 = 800000000; // Gas limit of the Genesis block.

pub const MAXIMUM_EXTRA_DATA_SIZE: u64 = 32; // Maximum size extra data may be after Genesis.
pub const EXP_BYTE_GAS: u64 = 10; // Times ceil(log256(exponent)) for the EXP instruction.
pub const SLOAD_GAS: u64 = 50; // Multiplied by the number of 32-byte words that are copied (round up) for any *COPY operation and added.
pub const CALL_VALUE_TRANSFER_GAS: u64 = 9000; // Paid for CALL when the value transfer is non-zero.
pub const CALL_NEW_ACCOUNT_GAS: u64 = 25000; // Paid for CALL when the destination address didn't exist prior.
pub const TX_GAS: u64 = 21000; // Per transaction not creating a contract. NOTE: Not payable on data of calls between transactions.
pub const TX_GAS_CONTRACT_CREATION: u64 = 53000; // Per transaction that creates a contract. NOTE: Not payable on data of calls between transactions.
pub const TX_DATA_ZERO_GAS: u64 = 4; // Per byte of data attached to a transaction that equals zero. NOTE: Not payable on data of calls between transactions.
pub const QUAD_COEFF_DIV: u64 = 512; // Divisor for the quadratic particle of the memory cost equation.
pub const LOG_DATA_GAS: u64 = 8; // Per byte in a LOG* operation's data.
pub const CALL_STIPEND: u64 = 2300; // Free gas given at beginning of call.

pub const SHA3_GAS: u64 = 30; // Once per SHA3 operation.
pub const SHA3_WORD_GAS: u64 = 6; // Once per word of the SHA3 operation's data.

pub const SSTORE_SET_GAS: u64 = 20000; // Once per SLOAD operation.
pub const SSTORE_RESET_GAS: u64 = 5000; // Once per SSTORE operation if the zeroness changes from zero.
pub const SSTORE_CLEAR_GAS: u64 = 5000; // Once per SSTORE operation if the zeroness doesn't change.
pub const SSTORE_REFUND_GAS: u64 = 15000; // Once per SSTORE operation if the zeroness changes to zero.

pub const NET_SSTORE_NOOP_GAS: u64 = 200; // Once per SSTORE operation if the value doesn't change.
pub const NET_SSTORE_INIT_GAS: u64 = 20000; // Once per SSTORE operation from clean zero.
pub const NET_SSTORE_CLEAN_GAS: u64 = 5000; // Once per SSTORE operation from clean non-zero.
pub const NET_SSTORE_DIRTY_GAS: u64 = 200; // Once per SSTORE operation from dirty.

pub const NET_SSTORE_CLEAR_REFUND: u64 = 15000; // Once per SSTORE operation for clearing an originally existing storage slot
pub const NET_SSTORE_RESET_REFUND: u64 = 4800; // Once per SSTORE operation for resetting to the original non-zero value
pub const NET_SSTORE_RESET_CLEAR_REFUND: u64 = 19800; // Once per SSTORE operation for resetting to the original zero value

pub const SSTORE_SENTRY_GAS_EIP2200: u64 = 2300; // Minimum gas required to be present for an SSTORE call, not consumed
pub const SSTORE_SET_GAS_EIP2200: u64 = 20000; // Once per SSTORE operation from clean zero to non-zero
pub const SSTORE_RESET_GAS_EIP2200: u64 = 5000; // Once per SSTORE operation from clean non-zero to something else
pub const SSTORE_CLEARS_SCHEDULE_REFUND_EIP2200: u64 = 15000; // Once per SSTORE operation for clearing an originally existing storage slot

pub const JUMPDEST_GAS: u64 = 1; // Once per JUMPDEST operation.
pub const EPOCH_DURATION: u64 = 30000; // Duration between proof-of-work epochs.

pub const CREATE_DATA_GAS: u64 = 200; //
pub const CALL_CREATE_DEPTH: u64 = 1024; // Maximum depth of call/create stack.
pub const EXP_GAS: u64 = 10; // Once per EXP instruction
pub const LOG_GAS: u64 = 375; // Per LOG* operation.
pub const COPY_GAS: u64 = 3; //
pub const STACK_LIMIT: u64 = 1024; // Maximum size of VM stack allowed.
pub const TIER_STEP_GAS: u64 = 0; // Once per operation, for a selection of them.
pub const LOG_TOPIC_GAS: u64 = 375; // Multiplied by the * of the LOG*, per LOG transaction. e.g. LOG0 incurs 0 * c_txLogTopicGas, LOG4 incurs 4 * c_txLogTopicGas.
pub const CREATE_GAS: u64 = 32000; // Once per CREATE operation & contract-creation transaction.
pub const CREATE2_GAS: u64 = 32000; // Once per CREATE2 operation
pub const SELFDESTRUCT_REFUND_GAS: u64 = 24000; // Refunded following a selfdestruct operation.
pub const MEMORY_GAS: u64 = 3; // Times the address of the (highest referenced byte in memory + 1). NOTE: referencing happens on read, write and in instructions such as RETURN and CALL.

pub const TX_DATA_NON_ZERO_GAS_FRONTIER: u64 = 68; // Per byte of data attached to a transaction that is not equal to zero. NOTE: Not payable on data of calls between transactions.
pub const TX_DATA_NON_ZERO_GAS_EIP2028: u64 = 16; // Per byte of non zero data attached to a transaction after EIP 2028 (part in Istanbul)
pub const TX_ACCESS_LIST_ADDRESS_GAS: u64 = 2400; // Per address specified in EIP 2930 access list
pub const TX_ACCESS_LIST_STORAGE_KEY_GAS: u64 = 1900; // Per storage key specified in EIP 2930 access list

// These have been changed during the course of the chain
pub const CALL_GAS_FRONTIER: u64 = 40; // Once per CALL operation & message call transaction.
pub const CALL_GAS_EIP150: u64 = 700; // Static portion of gas for CALL-derivates after EIP 150 (Tangerine)
pub const BALANCE_GAS_FRONTIER: u64 = 20; // The cost of a BALANCE operation
pub const BALANCE_GAS_EIP150: u64 = 400; // The cost of a BALANCE operation after Tangerine
pub const BALANCE_GAS_EIP1884: u64 = 700; // The cost of a BALANCE operation after EIP 1884 (part of Istanbul)
pub const EXTCODE_SIZE_GAS_FRONTIER: u64 = 20; // Cost of EXTCODESIZE before EIP 150 (Tangerine)
pub const EXTCODE_SIZE_GAS_EIP150: u64 = 700; // Cost of EXTCODESIZE after EIP 150 (Tangerine)
pub const SLOAD_GAS_FRONTIER: u64 = 50;
pub const SLOAD_GAS_EIP150: u64 = 200;
pub const SLOAD_GAS_EIP1884: u64 = 800; // Cost of SLOAD after EIP 1884 (part of Istanbul)
pub const SLOAD_GAS_EIP2200: u64 = 800; // Cost of SLOAD after EIP 2200 (part of Istanbul)
pub const EXTCODE_HASH_GAS_CONSTANTINOPLE: u64 = 400; // Cost of EXTCODEHASH (introduced in Constantinople)
pub const EXTCODE_HASH_GAS_EIP1884: u64 = 700; // Cost of EXTCODEHASH after EIP 1884 (part in Istanbul)
pub const SELFDESTRUCT_GAS_EIP150: u64 = 5000; // Cost of SELFDESTRUCT post EIP 150 (Tangerine)

// EXP has a dynamic portion depending on the size of the exponent
pub const EXP_BYTE_FRONTIER: u64 = 10; // was set to 10 in Frontier
pub const EXP_BYTE_EIP158: u64 = 50; // was raised to 50 during Eip158 (Spurious Dragon)

// Extcodecopy has a dynamic AND a static cost. This represents only the
// static portion of the gas. It was changed during EIP 150 (Tangerine)
pub const EXTCODE_COPY_BASE_FRONTIER: u64 = 20;
pub const EXTCODE_COPY_BASE_EIP150: u64 = 700;

// CreateBySelfdestructGas is used when the refunded account is one that does
// not exist. This logic is similar to call.
// Introduced in Tangerine Whistle (Eip 150)
pub const CREATE_BY_SELFDESTRUCT_GAS: u64 = 25000;

pub const MAX_CODE_SIZE: usize = 24576; // Maximum bytecode to permit for a contract

// Precompiled contract gas prices

pub const ECRECOVER_GAS: u64 = 3000; // Elliptic curve sender recovery gas price
pub const SHA256_BASE_GAS: u64 = 60; // Base price for a SHA256 operation
pub const SHA256_PER_WORD_GAS: u64 = 12; // Per-word price for a SHA256 operation
pub const RIPEMD160_BASE_GAS: u64 = 600; // Base price for a RIPEMD160 operation
pub const RIPEMD160_PER_WORD_GAS: u64 = 120; // Per-word price for a RIPEMD160 operation
pub const IDENTITY_BASE_GAS: u64 = 15; // Base price for a data copy operation
pub const IDENTITY_PER_WORD_GAS: u64 = 3; // Per-work price for a data copy operation

pub const BN256_ADD_GAS_BYZANTIUM: u64 = 500; // Byzantium gas needed for an elliptic curve addition
pub const BN256_ADD_GAS_ISTANBUL: u64 = 150; // Gas needed for an elliptic curve addition
pub const BN256_SCALAR_MUL_GAS_BYZANTIUM: u64 = 40000; // Byzantium gas needed for an elliptic curve scalar multiplication
pub const BN256_SCALAR_MUL_GAS_ISTANBUL: u64 = 6000; // Gas needed for an elliptic curve scalar multiplication
pub const BN256_PAIRING_BASE_GAS_BYZANTIUM: u64 = 100000; // Byzantium base price for an elliptic curve pairing check
pub const BN256_PAIRING_BASE_GAS_ISTANBUL: u64 = 45000; // Base price for an elliptic curve pairing check
pub const BN256_PAIRING_PER_POINT_GAS_BYZANTIUM: u64 = 80000; // Byzantium per-point price for an elliptic curve pairing check
pub const BN256_PAIRING_PER_POINT_GAS_ISTANBUL: u64 = 34000; // Per-point price for an elliptic curve pairing check

pub const BLS12381_G1_ADD_GAS: u64 = 600; // Price for BLS12-381 elliptic curve G1 point addition
pub const BLS12381_G1_MUL_GAS: u64 = 12000; // Price for BLS12-381 elliptic curve G1 point scalar multiplication
pub const BLS12381_G2_ADD_GAS: u64 = 4500; // Price for BLS12-381 elliptic curve G2 point addition
pub const BLS12381_G2_MUL_GAS: u64 = 55000; // Price for BLS12-381 elliptic curve G2 point scalar multiplication
pub const BLS12381_PAIRING_BASE_GAS: u64 = 115000; // Base gas price for BLS12-381 elliptic curve pairing check
pub const BLS12381_PAIRING_PER_PAIR_GAS: u64 = 23000; // Per-point pair gas price for BLS12-381 elliptic curve pairing check
pub const BLS12381_MAP_G1_GAS: u64 = 5500; // Gas price for BLS12-381 mapping field element to G1 operation
pub const BLS12381_MAP_G2_GAS: u64 = 110000; // Gas price for BLS12-381 mapping field element to G2 operation

pub const QUORUM_MAXIMUM_EXTRA_DATA_SIZE: u64 = 65; // Maximum size extra data may be after Genesis.
// Quorum - payload for a transaction, the size of the buffer to 128kb to match the maximum allowed in chain config
pub const QUORUM_MAX_PAYLOAD_BUFFER_SIZE: u64 = 128;

// Gas discount table for BLS12-381 G1 and G2 multi exponentiation operations


pub const BLS12381_MULTI_EXP_DISCOUNT_TABLE: [u64; 128] = [1200, 888, 764, 641, 594, 547, 500, 453, 438, 423, 408, 394, 379, 364, 349, 334, 330, 326, 322, 318, 314, 310, 306, 302, 298, 294, 289, 285, 281, 277, 273, 269, 268, 266, 265, 263, 262, 260, 259, 257, 256, 254, 253, 251, 250, 248, 247, 245, 244, 242, 241, 239, 238, 236, 235, 233, 232, 231, 229, 228, 226, 225, 223, 222, 221, 220, 219, 219, 218, 217, 216, 216, 215, 214, 213, 213, 212, 211, 211, 210, 209, 208, 208, 207, 206, 205, 205, 204, 203, 202, 202, 201, 200, 199, 199, 198, 197, 196, 196, 195, 194, 193, 193, 192, 191, 191, 190, 189, 188, 188, 187, 186, 185, 185, 184, 183, 182, 182, 181, 180, 179, 179, 178, 177, 176, 176, 175, 174];

// The Go `var (...)` big.Int parameters.
use quorum_common::U256;

/// The bound divisor of the difficulty, used in the update calculations.
pub fn difficulty_bound_divisor() -> U256 {
    U256::from(2048u64)
}
/// Difficulty of the Genesis block.
pub fn genesis_difficulty() -> U256 {
    U256::from(131072u64)
}
/// The minimum that the difficulty may ever be.
pub fn minimum_difficulty() -> U256 {
    U256::from(131072u64)
}
/// The decision boundary on the blocktime duration used to determine whether difficulty
/// should go up or not.
pub fn duration_limit() -> U256 {
    U256::from(13u64)
}

/// Go `GetMaximumExtraDataSize`.
pub fn get_maximum_extra_data_size(is_quorum: bool) -> u64 {
    if is_quorum {
        QUORUM_MAXIMUM_EXTRA_DATA_SIZE
    } else {
        MAXIMUM_EXTRA_DATA_SIZE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quorum_params() {
        assert_eq!(GAS_LIMIT_BOUND_DIVISOR, 4096);
        assert_eq!(DEFAULT_MIN_GAS_LIMIT, 700000000);
        assert_eq!(GENESIS_GAS_LIMIT, 800000000);
        assert_eq!(QUORUM_MAXIMUM_EXTRA_DATA_SIZE, 65);
        assert_eq!(QUORUM_MAX_PAYLOAD_BUFFER_SIZE, 128);
        assert_eq!(get_maximum_extra_data_size(true), 65);
        assert_eq!(get_maximum_extra_data_size(false), 32);
        assert_eq!(BLS12381_MULTI_EXP_DISCOUNT_TABLE[127], 174);
    }
}
