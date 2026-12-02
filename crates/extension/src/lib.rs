//! Port of GoQuorum `extension/`: contract extension (share the state of a private contract with
//! a new party).
//!
//! # How it works
//!
//! The initiator deploys a *management contract* ([`contract`]) for the contract to extend, naming
//! the recipient (an admin account) and the recipient's PTM key. The existing parties vote on the
//! management contract (`doVote`); when all voted yes, the contract emits `CanPerformStateShare`,
//! and the node that created it sends the state of the contract to the recipient through the PTM
//! and stores the PTM hash in the management contract (`setSharedStateHash`), which emits
//! `StateShared`. The recipient's state processor sees that log and writes the state into its
//! private state ([`privacy_extension`]).
//!
//! # Wiring (for `bin/geth`)
//!
//! ```text
//! let handler   = Arc::new(JsonFileDataHandler::new(instance_dir));
//! let fetcher   = Arc::new(StateFetcher::new(blockchain.clone() as Arc<dyn ChainAccessor>));
//! let ext       = Arc::new(ExtensionHandler::new(ptm.clone()));
//! ext.support_multitenancy(blockchain.supports_multitenancy());
//! ext.set_psmr(blockchain.private_state_manager().psmr());          // PrivateStateMetadataResolver
//! blockchain.populate_set_private_state(Some(ext.set_private_state_hook()));
//! let service   = PrivacyService::new(ServiceConfig { ptm, node_client, account_manager,
//!                    data_handler: handler, state_fetcher: fetcher, api_backend_helper, chain_config })?;
//! rpc_apis.push(service.api());            // namespace "quorumExtension"
//! service.start()?;                        // after the eth service runs (subscribes the log watchers)
//! ...
//! service.stop();                          // on shutdown
//! ```
//!
//! `NodeClient` is the in-process `ethclient` with PTM support of a PSI (`node.AttachWithPSI`):
//! it must give a `quorum_accounts::abi::bind::ContractBackend` (calls, pending state, private
//! transactions through the PTM, log subscriptions) and the two transaction lookups the watchers
//! use. Everything else the service needs is passed in.
//!
//! # Gaps
//!
//! * `permission/core.CheckIfAdminAccount` (used by `ApproveExtension` and `ExtendContract`) is
//!   [`api::AdminChecker`], to be implemented with `quorum_permission` (which depends on nothing
//!   here) by the wiring; `None` means permissioned mode is off (Go: every account is an admin).

pub mod api;
pub mod backend;
pub mod contract;
pub mod data_handler;
pub mod privacy_extension;
pub mod state_fetcher;
pub mod types;

pub use api::{AdminChecker, PrivateExtensionApi};
pub use backend::{ApiBackendHelper, NodeClient, PrivacyService, ServiceConfig};
pub use data_handler::{DataHandler, JsonFileDataHandler, PsiContracts, EXTENSION_CONTRACT_DATA};
pub use privacy_extension::ExtensionHandler;
pub use state_fetcher::{ChainAccessor, StateFetcher};
pub use types::ExtensionContract;

#[cfg(test)]
mod tests;
