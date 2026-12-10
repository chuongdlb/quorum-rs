//! Port of `common/big.go`: commonly used big integers.

use num_bigint::BigInt;

pub fn big0() -> BigInt {
    BigInt::from(0)
}
pub fn big1() -> BigInt {
    BigInt::from(1)
}
pub fn big2() -> BigInt {
    BigInt::from(2)
}
pub fn big3() -> BigInt {
    BigInt::from(3)
}
pub fn big32() -> BigInt {
    BigInt::from(32)
}
pub fn big256() -> BigInt {
    BigInt::from(256)
}
pub fn big257() -> BigInt {
    BigInt::from(257)
}
