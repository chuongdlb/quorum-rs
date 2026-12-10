//! Port of GoQuorum `accounts/`: the account manager, URL and HD path types, the keystore
//! backend (web3 secret storage), the ABI encoder/decoder with the contract binding runtime
//! and code generator, the external (clef) signer, the Quorum pluggable account backend and
//! the smart card and USB hardware wallets.
//!
//! Go's blocking channel/goroutine style is kept: wallet and backend traits are synchronous
//! and a [`event::Feed`] built on bounded `std::sync::mpsc` channels delivers wallet events.

pub mod abi;
pub mod error;
pub mod event;
pub mod ethereum;
pub mod external;
pub mod hd;
pub mod keystore;
pub mod manager;
pub mod pluggable;
pub mod scwallet;
pub mod usbwallet;
pub mod url;
mod accounts;

pub use accounts::*;
pub use error::Error;
pub use hd::{
    default_iterator, ledger_live_iterator, parse_derivation_path, DerivationPath, DEFAULT_BASE_DERIVATION_PATH,
    DEFAULT_ROOT_DERIVATION_PATH, LEGACY_LEDGER_BASE_DERIVATION_PATH,
};
pub use manager::{Config, Manager};
pub use url::Url;
