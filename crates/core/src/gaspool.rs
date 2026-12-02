//! Port of `core/gaspool.go`.

use crate::error::Error;
use std::fmt;

/// GasPool tracks the amount of gas available during execution of the transactions in a
/// block. The zero value is a pool with zero gas available.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GasPool(pub u64);

impl GasPool {
    /// AddGas makes gas available for execution.
    pub fn add_gas(&mut self, amount: u64) -> &mut GasPool {
        if self.0 > u64::MAX - amount {
            panic!("gas pool pushed above uint64");
        }
        self.0 += amount;
        self
    }

    /// SubGas deducts the given amount from the pool if enough gas is available and returns an
    /// error otherwise.
    pub fn sub_gas(&mut self, amount: u64) -> Result<(), Error> {
        if self.0 < amount {
            return Err(Error::GasLimitReached);
        }
        self.0 -= amount;
        Ok(())
    }

    /// Gas returns the amount of gas remaining in the pool.
    pub fn gas(&self) -> u64 {
        self.0
    }
}

impl fmt::Display for GasPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}
