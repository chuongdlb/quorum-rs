//! Port of `consensus/istanbul/backend/contract/validator_contract_interface.go`: the
//! `getValidators()` call of the validator contract (selector `0xb7ab4db5`,
//! `function getValidators() view returns(address[])`).

use quorum_common::{Address, U256};
use quorum_consensus::Error;

use crate::config::ContractCaller;

/// `GetValidators`: calls the validator contract at `contract` against the state of
/// `block_number` and decodes the returned `address[]`.
pub fn get_validators(caller: Option<&dyn ContractCaller>, contract: &Address, block_number: Option<U256>) -> Result<Vec<Address>, Error> {
    let caller = caller.ok_or_else(|| Error::msg("no contract caller"))?;
    let selector = &quorum_common::keccak256(b"getValidators()").0[..4];
    let out = caller.call_contract(contract, selector, block_number).map_err(Error::msg)?;
    unpack_address_array(&out)
}

/// ABI decoding of a single `address[]` return value.
pub fn unpack_address_array(out: &[u8]) -> Result<Vec<Address>, Error> {
    if out.is_empty() {
        return Err(Error::msg("abi: attempting to unmarshall an empty string while arguments are expected"));
    }
    let bad = || Error::msg("abi: cannot marshal in to go type: length insufficient");
    let word = |at: usize| -> Result<&[u8], Error> { out.get(at..at + 32).ok_or_else(bad) };
    let to_usize = |w: &[u8]| -> Result<usize, Error> {
        if w[..24].iter().any(|b| *b != 0) {
            return Err(Error::msg("abi: offset or length larger than 64 bits"));
        }
        let v = u64::from_be_bytes(w[24..32].try_into().unwrap());
        usize::try_from(v).map_err(|_| Error::msg("abi: offset or length larger than 64 bits"))
    };
    let offset = to_usize(word(0)?)?;
    let len = to_usize(word(offset)?)?;
    let mut res = Vec::new();
    for i in 0..len {
        let w = word(offset + 32 + i * 32)?;
        res.push(Address::from_slice(&w[12..]));
    }
    Ok(res)
}
