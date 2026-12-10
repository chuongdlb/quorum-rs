//! Port of `core/vm/gas.go`.

use crate::common::{is_u64, low_u64};
use crate::errors::VmError;
use quorum_common::U256;

// Gas costs
pub const GAS_QUICK_STEP: u64 = 2;
pub const GAS_FASTEST_STEP: u64 = 3;
pub const GAS_FAST_STEP: u64 = 5;
pub const GAS_MID_STEP: u64 = 8;
pub const GAS_SLOW_STEP: u64 = 10;
pub const GAS_EXT_STEP: u64 = 20;

/// callGas returns the actual gas cost of the call.
///
/// The cost of gas was changed during the homestead price change HF.
/// As part of EIP 150 (TangerineWhistle), the returned gas is gas - base * 63 / 64.
pub fn call_gas(is_eip150: bool, available_gas: u64, base: u64, call_cost: &U256) -> Result<u64, VmError> {
    if is_eip150 {
        let available_gas = available_gas.wrapping_sub(base);
        let gas = available_gas - available_gas / 64;
        // If the bit length exceeds 64 bit we know that the newly calculated "gas" for EIP150
        // is smaller than the requested amount. Therefore we return the new gas instead
        // of returning an error.
        if !is_u64(call_cost) || gas < low_u64(call_cost) {
            return Ok(gas);
        }
    }
    if !is_u64(call_cost) {
        return Err(VmError::GasUintOverflow);
    }
    Ok(low_u64(call_cost))
}
