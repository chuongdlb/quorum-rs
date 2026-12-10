//! Port of `consensus/misc`.

mod dao;
mod forks;

pub use dao::{apply_dao_hard_fork, verify_dao_header_extra_data, BadNoDaoExtra, BadProDaoExtra, ERR_BAD_NO_DAO_EXTRA, ERR_BAD_PRO_DAO_EXTRA};
pub use forks::verify_fork_hashes;
