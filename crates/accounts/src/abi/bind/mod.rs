//! Port of the runtime half of `accounts/abi/bind`: the backend interfaces, `BoundContract`,
//! the transaction authorisation helpers and `WaitMined`/`WaitDeployed`, including Quorum's
//! private transaction (`PrivateFrom`/`PrivateFor`/privacy marker) support.

mod auth;
mod backend;
mod base;
#[cfg(test)]
mod tests;
mod util;

pub use auth::*;
pub use backend::*;
pub use base::*;
pub use util::*;

/// Go `ErrNoCode`.
pub const ERR_NO_CODE: &str = "no contract code at given address";
/// Go `ErrNoPendingState`.
pub const ERR_NO_PENDING_STATE: &str = "backend does not support pending state";
/// Go `ErrNoCodeAfterDeploy`.
pub const ERR_NO_CODE_AFTER_DEPLOY: &str = "no contract code after deployment";

/// The error type of the bind package; the message is Go's error text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindError(pub String);

impl BindError {
    pub fn new(s: impl Into<String>) -> BindError {
        BindError(s.into())
    }
}

impl std::fmt::Display for BindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BindError {}

impl From<crate::abi::AbiError> for BindError {
    fn from(e: crate::abi::AbiError) -> Self {
        BindError(e.0)
    }
}

impl From<crate::Error> for BindError {
    fn from(e: crate::Error) -> Self {
        BindError(e.to_string())
    }
}
