//! Port of `consensus/misc/dao.go`.

use crate::Error;
use quorum_common::U256;
use quorum_params::{dao_drain_list, dao_fork_block_extra, dao_fork_extra_range, dao_refund_contract, ChainConfig};
use quorum_state::StateDb;
use quorum_types::Header;
use std::sync::Arc;

/// ErrBadProDAOExtra is returned if a header doesn't support the DAO fork on a pro-fork
/// client.
#[derive(Debug)]
pub struct BadProDaoExtra;

impl std::fmt::Display for BadProDaoExtra {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("bad DAO pro-fork extra-data")
    }
}
impl std::error::Error for BadProDaoExtra {}

/// ErrBadNoDAOExtra is returned if a header does support the DAO fork on a no-fork client.
#[derive(Debug)]
pub struct BadNoDaoExtra;

impl std::fmt::Display for BadNoDaoExtra {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("bad DAO no-fork extra-data")
    }
}
impl std::error::Error for BadNoDaoExtra {}


fn sentinel_pro() -> &'static Error {
    static E: std::sync::OnceLock<Error> = std::sync::OnceLock::new();
    E.get_or_init(|| Error::Other(Arc::new(BadProDaoExtra)))
}

fn sentinel_no() -> &'static Error {
    static E: std::sync::OnceLock<Error> = std::sync::OnceLock::new();
    E.get_or_init(|| Error::Other(Arc::new(BadNoDaoExtra)))
}

/// `misc.ErrBadProDAOExtra` (one shared instance, so `==` keeps Go's identity semantics).
#[allow(non_snake_case)]
pub fn ERR_BAD_PRO_DAO_EXTRA() -> Error {
    sentinel_pro().clone()
}

/// `misc.ErrBadNoDAOExtra`.
#[allow(non_snake_case)]
pub fn ERR_BAD_NO_DAO_EXTRA() -> Error {
    sentinel_no().clone()
}

/// VerifyDAOHeaderExtraData validates the extra-data field of a block header to ensure it
/// conforms to DAO hard-fork rules.
///
/// DAO hard-fork extension to the header validity:
///
///   a) if the node is no-fork, do not accept blocks in the [fork, fork+10) range with the
///      fork specific extra-data set
///   b) if the node is pro-fork, require blocks in the specific range to have the unique
///      extra-data set.
pub fn verify_dao_header_extra_data(config: &ChainConfig, header: &Header) -> Result<(), Error> {
    // Short circuit validation if the node doesn't care about the DAO fork
    let dao_block = match &config.dao_fork_block {
        None => return Ok(()),
        Some(b) => *b,
    };
    // Make sure the block is within the fork's modified extra-data range
    let limit = dao_block.wrapping_add(dao_fork_extra_range());
    if header.number < dao_block || header.number >= limit {
        return Ok(());
    }
    // Depending on whether we support or oppose the fork, validate the extra-data contents
    if config.dao_fork_support {
        if header.extra != dao_fork_block_extra() {
            return Err(ERR_BAD_PRO_DAO_EXTRA());
        }
    } else if header.extra == dao_fork_block_extra() {
        return Err(ERR_BAD_NO_DAO_EXTRA());
    }
    // All ok, header has the same extra-data we expect
    Ok(())
}

/// ApplyDAOHardFork modifies the state database according to the DAO hard-fork rules,
/// transferring all balances of a set of DAO accounts to a single refund contract.
pub fn apply_dao_hard_fork(statedb: &StateDb) {
    let refund = dao_refund_contract();
    // Retrieve the contract to refund balances into
    if !statedb.exist(&refund) {
        statedb.create_account(&refund);
    }

    // Move every DAO account and extra-balance account funds into the refund contract
    for addr in dao_drain_list() {
        statedb.add_balance(&refund, &statedb.get_balance(&addr));
        statedb.set_balance(&addr, &U256::ZERO);
    }
}
